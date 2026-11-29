# Spike phase1-grant — grants (bit 0x8000) y poderes de rangos

Demostración técnica CONTRA EL FIXTURE LOCAL de TeaSpeak 1.5.6 (servicio
`teaspeak` de dev.compose.yml, contenedor `teaspeak-editor-teaspeak-1`) que
responde las 8 preguntas del protocolo que diseñan la Fase 3 (soporte
«grant») y las acciones de rango de las probes. NADA de código de producción:
solo evidencia. El arnés es el de los tests live de `bed-core`
(`probe_actions_live.rs` / `probe_scenario_live.rs`): admin con la identidad
enrolada del perfil `local` (`BedConnection` + `LiveServerApi` + `GuardedApi`
en `test_mode`/G5) y probes con `ProbeManager::spawn` para el lado de bajo
poder. Los comandos crudos van por `BedConnection::exec_lines` (admin) y
`Probe::exec` (probe).

**No es código de producción** — es evidencia para el diseño. El hallazgo
central: **TeaSpeak 1.5.6 NO expone mitades grant escribibles por el
protocolo de cliente** (ver 0.3) y member-add lo rige el par
`i_server_group_member_add_power` / `i_server_group_needed_member_add_power`
con semántica `>=` (ver 0.8).

## Uso

Todo dentro del contenedor dev (D13):

```bash
DC="docker compose -f dev.compose.yml"
$DC run --rm dev cargo run -q -p phase1-grant -- grant-io      # 0.1–0.4
$DC run --rm dev cargo run -q -p phase1-grant -- grant-synth   # E1–E5 (segunda tanda)
$DC run --rm dev cargo run -q -p phase1-grant -- power-codes   # 0.5–0.6, 0.8
$DC run --rm dev cargo run -q -p phase1-grant -- cleanup       # 0.7 + barrido final
```

Argumentos:

```
--address HOST:PORT   (default: teaspeak:9987; SOLO el fixture local)
--stay SEGUNDOS       (conexión admin abierta tras el run; default 0)
```

La evidencia cruda del cable sale por STDOUT (`>` = cliente→server, `<` =
server→cliente, `\s` tal cual; las líneas `<` entrantes se reconstruyen
canónicamente desde las partes parseadas — la tabla de escapes es mínima y
canónica, así que reproducen los bytes). `RUST_LOG` controla el nivel de las
capas bed-conn/bed-core (default `warn`). Ejecuciones de referencia en
`./.data/phase1-grant/*.out|err`.

Disciplina (dura, patrón del modo caps de phase0): toda entidad lleva
prefijo `[mcp-test]`; al final de CADA modo se barre TODO (canales force,
grupos de server/canal force, filas de la base de clientes) y se VERIFICA
con listados frescos que queda CERO — el spike sale ≠ 0 si queda algo.
Máximo 3 conexiones simultáneas (admin + 2 probes). Secretos: la master key
solo descifra la identidad del perfil dentro del programa; jamás se imprime
material de identidades ni tokens.

## Resultado obtenido (2026-11-28, TeaSpeak 1.5.6 local)

Servidor `TeaSpeak 1.5.6 [Build: 1622030009]`; los tres modos terminan exit 0
con «verificación final: CERO entidades [mcp-test]». Permiso de prueba en
todos los niveles: `i_client_talk_power` (permid 309 → mitad grant teórica
33077 = 0x8135).

### 0.1 Lectura de filas grant — NO HAY filas grant en los `*permlist`

En `servergrouppermlist` (con Y sin `-permsid`) la fila grant NO llega como
fila separada: hay UNA fila por permid, y su `permvalue` es lo último que se
escribió (ver 0.3: el grant-write la pisó). Formato tras escribir el normal
(50) y luego la «mitad grant» (42):

```text
> servergrouppermlist sgid=375 -permsid
< notifyservergrouppermlist sgid=375 permsid=b_group_is_permanent permvalue=1 permnegated=0 permskip=0|permsid=i_client_talk_power permvalue=42 permnegated=0 permskip=0
> servergrouppermlist sgid=375
< notifyservergrouppermlist sgid=375 permid=162 permvalue=1 permnegated=0 permskip=0|permid=309 permvalue=42 permnegated=0 permskip=0
```

La ÚNICA vista donde las mitades grant aparecen (con el bit 0x8000 en `p`)
es `permoverview`, y solo para grants YA ALMACENADOS (Server Admin trae el
suyo sembrado, v=75); ningún grant escrito por nosotros produjo una:

```text
--- [3d] permoverview de la ADMIN pidiendo cldbid=388 (la probe) ---
   [admin vista] t=0 id1=9 id2=0 p=309 v=75 n=0 s=0
   [admin vista] t=0 id1=9 id2=0 p=33077 v=75 n=0 s=0  ← ¡BIT 0x8000! (mitad grant del id 309)
   (2 filas del permiso entre 607 partes; id1≠388-grupo ⇒ el server respondió con las filas de la ADMIN)
--- [3] permoverview VISTA PROPIA de la probe (miembro del grupo, cid=4) ---
   [probe vista propia] t=0 id1=375 id2=0 p=309 v=42 n=0 s=0      (sin fila grant)
```
Repetido en los 5 niveles (`channelgrouppermlist`, `clientpermlist`,
`channelpermlist`, `channelclientpermlist`): mismo comportamiento, UNA fila
por permid, sin bit en ninguna parte. Nota: `permoverview` IGNORA el cldbid
de otro cliente y devuelve las filas de QUIEN PREGUNTA (quirk, ver
«Sorpresas») — para la vista propia hace falta preguntar DESDE la conexión
del cliente, y aun así exige `b_client_permissionoverview_own` (264):
sin ella → `2568 failed_permid=264`.

### 0.2 Bug actual de `parse_perm_entries` — el grant-write PISA el valor normal

El camino de producción (`LiveServerApi::permissions` → `parse_perm_entries`)
sobre el grupo con la fila pisada (50 → 42 por el grant-write):

```text
== 0.2 camino de producción (LiveServerApi::permissions → parse_perm_entries) ==
   PermEntry { name: "b_group_is_permanent", id: None, value: 1, negated: 0, skip: 0 }
   PermEntry { name: "i_permission_modify_power", id: None, value: 33, negated: 0, skip: 0 }
   PermEntry { name: "b_client_permissionoverview_own", id: None, value: 1, negated: 0, skip: 0 }
   PermEntry { name: "i_client_talk_power", id: None, value: 60, negated: 0, skip: 0 }
   → 4 entradas (parse_perm_entries NO ve filas grant separadas: una sola fila por permsid)
```

**Riesgo exacto**: NO hay dos `PermEntry` con el mismo nombre (el server no
devuelve duplicados), pero SÍ hay corrupción silenciosa: un grant-write
(`permid=<id|0x8000>`) es aceptado con `error id=0` y PISA el `permvalue`
normal (50 → 42; las flags `permnegated`/`permskip` también viajan). Un
`perm_list`/snapshot posterior capturaría 42 como si fuera el VALOR NORMAL y
un restore lo reescribiría como normal — el dato «grant» corrompe el dato
«valor» aunque el parseo nunca vea duplicados. `remove_permissions(name)`
borra LA fila única (normal+grant son la misma fila, ver 0.4).

### 0.3 Escritura del grant — ACEPTADA pero con el bit DESPELOTADO (coalesce)

`servergroupaddperm sgid=N permid=<id|0x8000> permvalue=42` → `error id=0`,
y la lectura muestra UNA fila `permid=309 permvalue=42`: TeaSpeak STRIPPEA el
bit y escribe la mitad NORMAL (el grant column no se toca: la vista propia de
la probe en `permoverview` nunca muestra `p=33077`, ni siquiera después de
dar `i_permission_modify_power=33` al grupo — la fila grant de Server Admin
no se deriva de ese permiso, es un valor sembrado). Variantes probadas:

| Comando / variante | Resultado | Efecto real |
|---|---|---|
| `servergroupaddperm sgid=N permid=<id\|0x8000> permvalue=V` | `error id=0` | escribe la mitad NORMAL (V pisa `permvalue`) |
| `servergroupaddperm sgid=N permsid=<name> permvalue=V` | `error id=0` | idéntico (mitad normal) |
| `permid=<id\|0x8000> permvalue=V permnegated=1 permskip=1` | `error id=0` | idéntico; además pisa las flags de la fila normal |

Formato EXACTO aceptado (pero de efecto «normal»):

```text
> servergroupaddperm sgid=375 permid=33077 permvalue=42
< error id=0 msg=ok
> servergroupaddperm sgid=375 permsid=i_client_talk_power permvalue=60
< error id=0 msg=ok
```

Niveles: el hallazgo mínimo se REPITE en los cinco comandos existentes en
este server — `servergroupaddperm`, `channelgroupaddperm`,
`channeladdperm`, `clientaddperm`, `channelclientaddperm` — todos aceptan
`permid=<id|0x8000> permvalue=N` con `error id=0` y todos coalescen en la
mitad normal (lecturas de cada nivel en `grant_io.out`). **CONCLUSIÓN
BLOQUEANTE para Fase 3: la mitad grant NO es escribible por el protocolo de
cliente en TeaSpeak 1.5.6; el soporte «grant» solo puede LEERSE (rows
`p=<id|0x8000>` de `permoverview`, que además solo refleja grants ya
almacenados) y NUNCA escribirse con estos comandos.**

### 0.4 Borrado del grant — las TRES formas borran LA MISMA fila única

(Alcance: grupos SIN grants almacenados — ver la segunda tanda, E5, para el
comportamiento sobre un grupo CON grants heredados.)

```text
> servergroupdelperm sgid=375 permid=33077      # con bit
< error id=0 msg=ok                             # la fila desaparece
> servergroupdelperm sgid=375 permid=309        # SIN bit
< error id=0 msg=ok                             # la fila desaparece
> servergroupdelperm sgid=375 permsid=i_client_talk_power
< error id=0 msg=ok                             # la fila desaparece
```

Con `permsid` se borra «normal y grant» a la vez porque en el storage son
UNA fila. Con `permid` da igual llevar el bit o no: mismo resultado.

### 0.5 Códigos de error — SIEMPRE 2568 con `failed_permid`, sin bit 0x8000

Probe invitada (solo Guest) denegada en las cuatro acciones:

```text
> [probe [mcp-test] (TESTER-p5a)] servergroupaddclient sgid=369 cldbid=387
< [probe] error id=2568 msg=insufficient\sclient\spermissions failed_permid=202
   [servergroupaddclient] id=2568 DENIED failed_permid=202 → 'i_client_needed_permission_modify_power'
> [probe [mcp-test] (TESTER-p5a)] servergroupdelclient sgid=369 cldbid=387
< [probe] error id=2568 msg=insufficient\sclient\spermissions failed_permid=202
   [servergroupdelclient] id=2568 DENIED failed_permid=202 → 'i_client_needed_permission_modify_power'
> [probe [mcp-test] (TESTER-p5a)] setclientchannelgroup cgid=368 cid=6 cldbid=387
< [probe] error id=2568 msg=insufficient\sclient\spermissions failed_permid=185
   [setclientchannelgroup] id=2568 DENIED failed_permid=185 → 'i_channel_group_member_add_power'
> [probe [mcp-test] (TESTER-p5a)] clientaddperm cldbid=387 permsid=i_client_talk_power permvalue=100 permskip=0
< [probe] error id=2568 msg=insufficient\sclient\spermissions failed_permid=197
   [clientaddperm] id=2568 DENIED failed_permid=197 → 'i_permission_modify_power'
```

* `failed_permid` NUNCA llegó con el bit 0x8000 (comprobado en todas las
  denegaciones de los tres modos).
* NO nombra los poderes del par 191/192: nombra la COMPUERTA de cliente
  (202) o el poder específico de la operación (185 para grupos de canal,
  197 para modificar permisos de otro cliente).
* La denegación por escribir VALORES por encima del grant propio también es
  `2568/failed_permid=197` (ver «Techo de escritura»).

### 0.6 Self vs other — DOS reglas distintas (más una compuerta previa)

Con el objetivo `t50` (needed 50/50) y todos los grupos del actor llevando
la compuerta `i_client_permission_modify_power=75` (sin ella TODO deniega
con `failed_permid=202`, ver «Sorpresas»):

```text
   [i_server_group_self_add_power=75] AÑADIRSE A SÍ MISMA → ALLOWED (error id=0)
   [i_server_group_self_add_power=75] AÑADIR A OTRA → id=2568 DENIED failed_permid=177 → 'i_server_group_member_add_power'
   [i_group_member_add_power=75] AÑADIRSE A SÍ MISMA → id=2568 DENIED failed_permid=178 → 'i_server_group_self_add_power'
   [i_group_member_add_power=75] AÑADIR A OTRA → id=2568 DENIED failed_permid=177 → 'i_server_group_member_add_power'
```

* El SELF-add lo rige `i_server_group_self_add_power` (178): con 75 puede
  añadirse a sí misma y NO a otra.
* El OTHER-add lo rige `i_server_group_member_add_power` (177): con solo el
  191 (`i_group_member_add_power`) no puede NI lo uno NI lo otro (el error
  nombra 178 para self y 177 para other — el server SIEMPRE nombra el
  poder exacto que falta).
* Sorpresa: el par 191/192 (`i_group_*`) NO INTERVIENE en
  `servergroupaddclient` de este server (nunca aparece en ningún 2568).

### 0.7 `clientdbdelete` — la membresía queda ZOMBI y bloquea `servergroupdel`

La víctima (cldbid 390) tenía: membresía en `[mcp-test] p7-sgrp` (sgid 378),
`clientaddperm` de `i_client_talk_power=100` y `setclientchannelgroup` de
`[mcp-test] p7-cgrp` en `[mcp-test] p7-chan` (cid 6). Antes del borrado, las
tres filas vivían (`servergroupsbyclientid` con fila, `clientpermlist` con
fila, `servergroupclientlist` con fila). Después de `clientdbdelete cldbid=390`:

```text
--- servergroupsbyclientid ---
> servergroupsbyclientid cldbid=390
< notifyservergroupsbyclientid name=[mcp-test]\sp7-sgrp sgid=378 cldbid=390     ← ¡ZOMBI! (NO 1281)
--- clientpermlist ---
> clientpermlist cldbid=390 -permsid
< error id=1281 msg=sql\sempty\sresult\sset                                     ← los permisos de cliente SÍ se arrastran
--- servergroupclientlist ---
> servergroupclientlist sgid=378
< error id=1281 msg=sql\sempty\sresult\sset                                     ← ya no LISTA al zombi
== ¿el zombi bloquea servergroupdel force=0? ==
   delete_group force=0 → ERROR: server error: command error (id 4867): the target group isn't empty
```

* La membresía NO se arrastra: queda zombi, invisible para
  `servergroupclientlist` pero viva para `servergroupsbyclientid`, y BLOQUEA
  `servergroupdel force=0` con **4867** «the target group isn't empty».
  Esto evidencia el orden del cleanup del gestor de probes (quitar
  membresías ANTES de `clientdbdelete`) también en el FIXTURE LOCAL.
* Los permisos de CLIENTE se arrastran con la fila (1281).
* La asignación de grupo de canal NO es observable: `channelgroupclientlist`
  responde SIEMPRE `1281` en TeaSpeak 1.5.6 (re-confirmado aquí con la
  asignación viva delante; quirk ya conocido de la Fase 2 — la única fuente
  es el Book de la propia conexión, mientras esté conectada).
* `client_db_info(cldbid)` → `None` (la fila de la base desaparece).

### 0.8 El par que rige member-add — SOLO `i_server_group_*` (177/179), semántica `>=`

Objetivos con AMBOS needed (`i_group_needed_member_add_power` e
`i_server_group_needed_member_add_power`) al mismo número (50 y 75); cada
actor lleva UN solo poder (más la compuerta 201=75). Matriz completa:

```text
   actor i_group_member_add_power=75 + víctima → p5-t50 (needed=50) : DENIED failed_permid=177 → 'i_server_group_member_add_power'
   actor i_group_member_add_power=75 + víctima → p5-t75 (needed=75) : DENIED failed_permid=177
   actor i_server_group_member_add_power=75 + víctima → p5-t50 (needed=50) : ALLOWED (error id=0)
   actor i_server_group_member_add_power=75 + víctima → p5-t75 (needed=75) : ALLOWED (error id=0)
   actor i_group_member_add_power=50 + víctima → p5-t50 (needed=50) : DENIED failed_permid=177
   actor i_group_member_add_power=50 + víctima → p5-t75 (needed=75) : DENIED failed_permid=177
```

* El par que EXIGE este server es
  **`i_server_group_member_add_power` (177) vs
  `i_server_group_needed_member_add_power` (179)**, con comparación `>=`
  (75 vs 75 → ALLOWED).
* El par `i_group_member_add_power` / `i_group_needed_member_add_power`
  (191/192) NO se consulta en `servergroupaddclient`: con 191=75 y 177=0 la
  add DENIEGA nombrando 177 aunque 191 ≥ needed; con 177=75 y 191=0 la add
  PASA aunque needed del 192 sea 50/75. Ni AND ni OR: el par 191/192 está
  fuera del chequeo.

### Techo de escritura (hallazgo extra, diseñará Fase 3 y las probes)

El EDITOR tiene `i_permission_modify_power=75` y NO puede escribir valores
por encima en NINGÚN nivel — ni needed en grupos objetivo ni el propio
`i_permission_modify_power` en un grupo nuevo:

```text
== techo (a) needed=100 en un grupo nuevo → denegado: 2568 failed_permid=Some(197)
== techo (b) i_permission_modify_power=100 en grupo propio → denegado: 2568 failed_permid=Some(197)
```

Toda la matriz 0.8 usa needed 50/75 por esto (100 era el valor pedido por la
pregunta; es INALCANZABLE para este editor — subir el techo exigiría tocar
Server Admin, prohibido por G2).

### Sorpresas / hallazgos extra

1. **Antiflood cuenta los DENEGADOS**: una ráfaga de denegaciones de una
   probe termina en `error id=3331 msg=flood\sban` (breve; el run con
   pacing de 1.2 s + reintento a los 5 s no volvió a pillarlo). Las probes
   de 4.2 deben espaciar intentos denegados y reintentar ante 3331.
2. **`permoverview` ignora el `cldbid` ajeno**: pidiendo la fila de la
   probe, la admin recibe SUS PROPIAS filas (id1=9, Server Admin).
   `LiveServerApi::perm_overview` sobre terceros devuelve las filas del
   EDITOR — 4.2 no puede usarlo para veredictos de probes (usar la conexión
   de la probe, que además exige `b_client_permissionoverview_own`=264).
3. **`531` «client is already a member»**: re-asignar un grupo ya asignado
   NO es idempotente (el server responde 531, no ok).
4. **`channelgroupclientlist` siempre 1281** (quirk conocido de 1.5.6,
   re-confirmado con asignación viva): el estado de grupos de canal de
   clientes solo es visible por el Book mientras el cliente está conectado.
5. **`b_group_is_permanent=1` viene SOLO** en todo grupo creado con
   `type=1` (ya conocido; presente en todas las lecturas de este spike).
6. **`failed_permid` jamás trae el bit 0x8000** en este server.
7. **`notifyservergroupsbyclientid`/notifies de cambios de grupo llegan
   dentro del exec** del propio `servergroupaddclient` (líneas
   `clid=… client_servergroups=…` en la evidencia de 0.6): el Book se
   actualiza en el mismo comando.
8. **`permidgetbyname` con un nombre desconocido NO falla**: devuelve
   `permid=0` con `error id=0` (E1). Un nombre sintético
   `i_needed_modify_power_*` «resuelve» a 0 — Fase 3 debe tratar el 0 como
   «no existe» y NO usar este comando para grants.
9. **`servergroupcopy` hereda los grants** de Server Admin (E3) pero el
   `*delperm permid=<id|0x8000>` NO borra grants: strippea el bit y borra
   la fila NORMAL (E5).

### Verificación de limpieza (patrón caps de phase0)

Cada modo termina barriendo TODO `[mcp-test]` (canales `force=true`, grupos
de server y de canal `force=true`, filas de la base vía `clientdblist` →
`clientdbdelete`) y verificando con listados FRESCOS:

```text
== verificación final: CERO entidades [[mcp-test]] (canales, grupos de server, grupos de canal, filas de DB) ==
```

Las cuatro ejecuciones finales (grant-io, grant-synth, power-codes y
cleanup — este último como barrido global final) salieron **exit 0** con esa
línea. El spike sale ≠ 0 si algo sobrevive.

## Segunda tanda: grant por nombre sintético y enforcement (E1–E5)

Contexto: Server Admin (sgid 9) del fixture SÍ tiene filas grant reales
(`p=<id>|0x8000 v=75` para casi todo; el fixture
`crates/bed-conn/tests/fixtures/permoverview.txt` las documenta — p. ej.
`p=309 v=75` seguido de `p=33077 v=75`, y `p=32790 v=75` para el 22; el
único valor distinto es `p=33087 v=5000`). E1–E5 prueban las rutas que la
primera tanda dejó sin cubrir. Modo: `grant-synth`. Orden real de
ejecución: E1 → E2 → E3 → E5 → E4 (E4 necesita el grant de Y ya quitado).
X = `i_client_talk_power` (309, grant 33077), Y = `i_channel_max_depth` (83,
grant 32851), E2 = `b_channel_create_temporary` (92, grant 32860).

### E1 — `permidgetbyname`: el nombre sintético NO existe (y devuelve 0 «ok»)

```text
> permidgetbyname permsid=i_client_talk_power
< permid=309
< error id=0 msg=ok          ← contraste: el comando FUNCIONA con nombres normales
> permidgetbyname permsid=i_needed_modify_power_b_virtualserver_select
< permid=0
< error id=0 msg=ok          ← el sintético «resuelve» a 0 SIN error
> permidgetbyname permsid=i_needed_modify_power_i_client_talk_power
< permid=0
< error id=0 msg=ok
```

El server NO conoce la forma `i_needed_modify_power_<permsid>`: no da 1538
ni el bit — devuelve `permid=0` con `error id=0`. **Trampa para Fase 3**:
un `permid=0` «ok» de `permidgetbyname` significa «no existe», no «permid
0»; no usar este comando para resolver nombres sintéticos.

### E2 — escritura del grant por nombre sintético: `1538 invalid parameter`

Scratch `[mcp-test] p2-sgrp` (sgid 383) con el valor NORMAL puesto primero
(`b_channel_create_temporary=1`):

```text
> servergroupaddperm sgid=383 permsid=i_needed_modify_power_b_channel_create_temporary permvalue=42
< error id=1538 msg=invalid\sparameter
--- E2 read-back A (servergrouppermlist -permsid) ---
> servergrouppermlist sgid=383 -permsid
< notifyservergrouppermlist sgid=383 permsid=b_channel_create_temporary permvalue=1 permnegated=0 permskip=0|permsid=b_group_is_permanent permvalue=1 permnegated=0 permskip=0
   [E2 veredicto lectura] fila sintética «i_needed_modify_power_…»: NO aparece; fila grant (permid=32860): NO aparece; fila normal «b_channel_create_temporary»: permvalue=1 (INTACTO)
--- E2 read-back B (permoverview de una probe MIEMBRO, con 264 en el scratch) ---
   [probe vista propia] t=0 id1=383 id2=0 p=92 v=1 n=0 s=0      (sin fila grant)
```

La escritura por nombre sintético se RECHAZA con **1538** (no coalesce ni
nada: el server no conoce el nombre). El valor normal queda INTACTO (v=1).
Y el borrado por nombre sintético también falla:

```text
> servergroupdelperm sgid=383 permsid=i_needed_modify_power_b_channel_create_temporary
< error id=1538 msg=invalid\sparameter
```

### E3 — `servergroupcopy` desde Server Admin SÍ hereda los grants

```text
> servergroupcopy ssgid=9 tsgid=0 name=[mcp-test]\sp2-copy type=1
< notifyservergroupcopied sgid=384
< error id=0 msg=ok
--- E3 permoverview de la probe MIEMBRO de la copia (X=i_client_talk_power) ---
   [probe vista propia] t=0 id1=384 id2=0 p=309 v=75 n=0 s=0
   [probe vista propia] t=0 id1=384 id2=0 p=33077 v=75 n=0 s=0  ← ¡BIT 0x8000! (mitad grant del id 309)
--- E3 permoverview de la probe (b_virtualserver_select) ---
   [probe vista propia] t=0 id1=384 id2=0 p=22 v=1 n=0 s=0
   [probe vista propia] t=0 id1=384 id2=0 p=32790 v=75 n=0 s=0  ← ¡BIT 0x8000! (mitad grant del id 22)
```

La copia (sgid 384, `[mcp-test] p2-copy`) hereda valores Y grants completos
de Server Admin — la ÚNICA vía observada para obtener un grupo con grants.
(Jamás se modifica el sgid 9; G2 aplica a las tools del bot, no a este
experimento crudo sobre una copia nueva.)

### E5 — borrar UN grant concreto: NO SE PUEDE (el delete también strippea el bit)

```text
--- E5 ANTES: filas de X e Y en la copia (camino de producción) ---
   PermEntry { name: "i_channel_max_depth", value: 10, negated: 0, skip: 0 }
   PermEntry { name: "i_client_talk_power", value: 75, negated: 0, skip: 0 }
> servergroupdelperm sgid=384 permid=32851        ← Y|0x8000
< error id=0 msg=ok
--- E5 DESPUÉS: filas de X e Y en la copia (producción) ---
   PermEntry { name: "i_client_talk_power", value: 75, negated: 0, skip: 0 }   ← ¡Y DESAPARECIÓ!
--- E5 permoverview de la probe: Y (i_channel_max_depth) ---
   [probe vista propia] t=0 id1=384 id2=0 p=32851 v=75 n=0 s=0  ← ¡BIT 0x8000! el GRANT SIGUE
--- E5 permoverview de la probe: X (i_client_talk_power) ---
   [probe vista propia] … p=309 v=75 … p=33077 v=75 …           ← X intacto (valor y grant)
```

El `permid=<Y|0x8000>` fue aceptado (`error id=0`) pero **borró la fila
NORMAL de Y** (el valor 10 de `i_channel_max_depth` desapareció) y el
**GRANT quedó intacto** (`p=32851 v=75` sigue en permoverview). Es decir:
el bit se strippea TAMBIÉN en el delete y las filas grant son inalcanzables
por `*delperm`. Corrección de alcance al 0.4 de la primera tanda: allí los
grupos scratch no tenían grants, así que el delete «borró la fila» — era
siempre la normal. Los grants solo son visibles (`permoverview`), no
borrables.

### E4 — enforcement: NO per-permiso; sin techo de valor en `clientaddperm`

Actor = probe MIEMBRO de la copia (197=75, 201=75, grants=75 de todo; Y sin
grant desde E5). Target = otra probe `[mcp-test]` (cldbid 397):

```text
> [probe …] clientaddperm cldbid=397 permsid=i_client_talk_power permvalue=40 permskip=0
< error id=0 msg=ok
   [X con grant (75)] ALLOWED (error id=0)
> [probe …] clientaddperm cldbid=397 permsid=i_channel_max_depth permvalue=40 permskip=0
< error id=0 msg=ok
   [Y sin grant (quitado en E5)] ALLOWED (error id=0)
> [probe …] clientaddperm cldbid=397 permsid=i_client_talk_power permvalue=100 permskip=0
< error id=0 msg=ok
   [CONTROL X=100 (> grant 75 y > 197=75)] ALLOWED (error id=0)      ← ¡NO se reprodujo el techo!
```

* **NO es modelo per-permiso**: escribir sobre un permiso SIN grant (Y)
  pasa igual que con grant (X) — el grant no actúa de techo.
* El techo global 197=75 de la primera tanda (2568/197 al escribir
  needed=100 en un GRUPO) tampoco se reprodujo aquí: `clientaddperm`
  aceptó un valor 100 > 75. Para permisos de CLIENTE lo observado es que
  manda la compuerta de cliente (201/202; la 0.5 vio 2568/202 y 2568/197
  para un invitado), sin techo de valor encima.
* No hubo ningún `failed_permid` nuevo: no hubo denegaciones.

### Conclusión de la segunda tanda

* **(a) ¿El grant es escribible por nombre? NO.** `permidgetbyname` ni si
  quiera conoce los sintéticos (devuelve `permid=0` «ok», E1) y
  `servergroupaddperm`/`servergroupdelperm` con nombre sintético responden
  `1538 invalid parameter` (E2). Combinado con la primera tanda (permid con
  bit → strippeado, escribe la mitad normal), **el grant NO es escribible
  NI borrable por el protocolo de cliente en TeaSpeak 1.5.6**.
* **(b) ¿Techo per-permiso o global?** Para escrituras a GRUPOS el techo
  observado es GLOBAL (el propio `i_permission_modify_power`=75 del actor;
  needed=100 → `2568/197`, primera tanda). NO es per-permiso: en E4 el
  permiso sin grant se escribió igual que el que tiene grant, y el control
  por encima del techo (100 > 75) TAMBIÉN pasó — para `clientaddperm` no se
  observó techo de valor alguno (manda la compuerta 201/202).
* **(c) ¿Se puede configurar «solo ciertos permisos»? NO por grants.** Las
  tres vías están cerradas con evidencia: (1) escribir grants — imposible
  (E2 + primera tanda); (2) borrar grants individuales — imposible (E5: el
  delete con bit borra la fila NORMAL y el grant sobrevive); (3) copiar de
  una plantilla — la copia trae TODOS los grants (E3) sin poder quitar
  ninguno. La ÚNICA manera de tener un grupo sin grants es crearlo con
  `servergroupadd` (nace sin grants — primera tanda); con grants, solo la
  copia completa de un grupo que ya los tenga. Fase 3 debe modelar los
  grants como SOLO-LECTURA (vía `permoverview`) y jamás como objetivo de
  escritura de las tools.

Limpieza de la segunda tanda: la ejecución final de `grant-synth` salió
**exit 0** con «verificación final: CERO entidades [[mcp-test]]» (la copia
sgid 384, el scratch y las tres probes quedaron fuera).
