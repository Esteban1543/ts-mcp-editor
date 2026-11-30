# Fase 5 — Diseño de los arreglos A/B (borrador para lanzar subagentes)

> Se lanza cuando la matriz Fase 3 termine. Cada arreglo va DETRÁS de un
> flag (default = comportamiento actual) y se mide re-corriendo
> b4/b5/b7/b6b + las órdenes del audit.

## A. Pre-snapshot PARCIAL por operación (la pieza grande — bed-core)

> **ESTADO: IMPLEMENTADO (Fase 5, agente A)** — detrás del flag
> `BOT_EDICION_PRESNAPSHOT=full|minimal` (default `full`, sin cambio de
> comportamiento). Detalle de lo implementado y desviaciones:
>
> * `CaptureScope` + `capture_scoped` en `crates/bed-core/src/snapshot.rs`
>   (reutiliza `perms_or_empty` y la tolerancia 1281 de `capture()`;
>   `capture()` queda intacto). Campo `scope` añadido a `Snapshot` — vive en
>   `snapshot.rs` (donde está definido el struct), no en `planner.rs` como
>   decía este borrador: `None` = captura completa (histórico; el JSON de
>   los snapshots full es byte-idéntico), `"minimal:<op>"` = rebanada.
>   Retrocompatible: los snapshots viejos cargan igual.
> * `PendingOp::capture_scope()` + `write_auto_snapshot(op)` leen el flag en
>   `crates/bot-edicion/src/tools/changes.rs`; el nombre del fichero sigue
>   `auto-<ts>-<seq>.json`. Sólo el valor exacto `minimal` activa el modo
>   (fail-safe). El Executor (restore/template_apply) y `snapshot_create`
>   SIGUEN capturando full SIEMPRE (documentado en `executor.rs`).
> * **Restore de un parcial**: [`snapshot::restore_target`] (bed-core)
>   levanta la rebanada sobre el estado vivo para que el diff sólo vea ESA
>   rebanada (restaurar un parcial restaura la rebanada y no borra nada
>   más). Test end-to-end en `tools/changes.rs`
>   (`restore_de_un_minimal_group_remove_client_…`). **PENDIENTE DE CABLEO
>   (1 línea, `tools/security.rs` NO era de este agente):**
>   `snapshot_restore_core` debe llamar
>   `let target = bed_core::snapshot::restore_target(&current, &target);`
>   tras cargar el objetivo y capturar el current. Hasta ese cableo, un
>   restore de un parcial por la tool real usaría la semántica exacta
>   (difearía las secciones vacías como «todo borrado») — mantener el flag
>   en `full` (default) hasta cablearlo. `snapshot_diff` con un parcial
>   tiene la misma interacción.
> * Comandos esperados por op (minimal): ver la tabla del doc del módulo
>   `snapshot.rs` (1-4 comandos por op simple frente a ~460 del full en
>   tamaño L).
> * Guards ANTES de capturar (el "además" de abajo): NO implementado en
>   este pase (queda como seguimiento: hoy el pre-snapshot se escribe y se
>   retira si el guard bloquea).

**Problema medido:** cada destructiva captura el servidor ENTERO (42 cmds
en vacío, ~800 en producción ⇒ ~3,5 min a 4 cmd/s). El 99 % de ese tiempo
es rate-limit.

**Diseño:** `write_auto_snapshot` (tools/changes.rs) y el `Executor`
capturan hoy TODO. Añadir `capture_scope: enum CaptureScope { Full,
Minimal }` (flag `BOT_EDICION_PRESNAPSHOT=full|minimal`, default `full`
hasta medir). En modo `minimal` cada `PendingOp` declara SU rebanada:

| Op | Rebanada mínima (suficiente para revertir la op) |
|---|---|
| `GroupRemoveClient` | `servergroupclientlist sgid` (miembros actuales) + permisos del grupo |
| `PermRemove` | `*permlist` del destino (solo los permisos que se van a quitar) |
| `ChannelDelete` | props+permisos del canal y subárbol (hijos), ocupantes |
| `GroupDelete` | permisos del grupo + miembros |
| `TokenDelete` | `tokenlist` (barato, 1 cmd) |
| `ServerEdit` | `server_info` (1 cmd) |
| `Plan` (restore/template) | SIGUE full (multi-paso, necesita todo) |

**Restauración:** `snapshot_restore` de un minimal restaura esa rebanada
(el formato es el MISMO Snapshot, con menos secciones rellenas — el
restore ya es tolerante a secciones vacías). Documentar la semántica en el
snapshot (campo `scope: "full"|"minimal:<op>"`).

**Además (independiente y barato):** los guards G1–G5 son PRE-FLIGHT — hoy
el motor captura y DESPUÉS descubre el bloqueo y borra el snapshot
(costo pagado en vano). Invertir: validar guards ANTES de capturar (el
`Blocked` ya sale antes de tocar red; basta ejecutar el mismo check antes
de `write_auto_snapshot`). Estima ahorro en TODAS las llamadas bloqueadas
(el audit de producción está lleno de G2/G3/2568 tras capturas).

**Archivos:** `crates/bed-core/src/snapshot.rs` (capture con scope),
`planner.rs` (Snapshot con campo scope), `executor.rs` +
`crates/bot-edicion/src/tools/changes.rs` (motor + PendingOp::scope).
Agente: coder-ultra (toca código con guards; riesgo medio-alto).

## B. Recuperación del rate tras flood (bed-conn, pequeño)

**Problema:** `notify_flood` divide a la mitad y NUNCA sube (4→2→1 para
siempre). Piso 1/s = cada destructiva de producción pasa de 3,5 min a 14.

**Diseño:** en `RateLimiter`, tras `RECOVERY_AFTER = 30 s` sin floods, el
rate sube un 25 % (hasta el rate configurado original). Guardar el rate
inicial (`RateLimiter::new` ya lo recibe). Test unitario con instantes
sintéticos (el patrón `book_slot(t0)` ya existe). Flag:
`BOT_EDICION_RATE_RECOVERY=on|off` (default on en dev, medir antes de
promover). Archivos: `crates/bed-conn/src/ratelimit.rs` (+ el actor ya
publica `note_rate`). Agente: coder-equilibrado.

## C. Batch multi-destino en perm_set / group_add_client (bot-edicion)

**Problema medido:** el audit tiene **437 perm_set** de 1 permiso cada uno
(p. ej. `i_group_sort_id` × 40 grupos). Cada llamada = 1 turno de modelo
(40 s p50) + 1-2 cmds.

**Diseño:** nueva tool `perm_set_multi` (NO cambiar `perm_set`):
`{"entries":[{"target_type":"server_group","group":"X","perms":[...]}, ...]}`
— la IA la usa cuando son >N entradas iguales. Un turno en lugar de 40.
Validación por entrada (catálogo + guards) con resultados por entrada.
Análogo opcional: `group_add_client_multi`. Archivos:
`crates/bot-edicion/src/tools/changes.rs` (+schema). Agente:
coder-equilibrado.

## D. Contexto del modelo: idioma único configurable (bot-edicion)

**Problema medido:** 102 KB de tools/list (≈ 25-30 K tokens por turno) con
todo duplicado EN/ES; el 79 % del wall de una orden es el modelo.

**Diseño:** env `BOT_EDICION_LANG=en|es|both` (default `both`, sin cambio
de comportamiento). En `tools/*`, las descripciones se construyen con un
helper que elige la mitad según la env (las descripciones ya son literales
"EN: … ES: …" — el helper las parte por el marcador o se duplican como
constantes EN/ES). INSTRUCTIONS igual. Estimación: ~40 % menos de tokens
de tools/list. Ojo con el test de los 13 ejemplos embebidos (el marcador
`Ejemplo / Example:` debe sobrevivir en ambos modos). Producto: decisión
D10 (bilingüe) — mantener `both` por defecto y que el dueño active el
recorte. Agente: coder-equilibrado.

## E. Config SIN código (aplicable HOY en producción)

| Ajuste | Efecto esperado (medido) |
|---|---|
| `rate_limit_cmds_per_sec = 10` en profiles.toml | destructive 3,5 min → ~1,4 min (0 floods observados en todas las corridas; matrix lo confirma a 20) |
| `BOT_EDICION_IDLE_SECS=900` | evita la reconexión de 1,7 s por orden esporádica |
| `client_mode = "teaspeak"` | elimina el intento doble de auto |
| (opcional) dar `b_client_ignore_antiflood` al grupo del bot | el servidor nunca lo frena |

## Medición A/B (al terminar los arreglos)

Re-corrida de `bench --cases b4,b5,b6b,b7,b8 --label fix-<letra>-...` con
cada flag activado vs línea base de la matriz; comparar medianas. Para D:
medir bytes de tools/list (objetivo −40 %) y, si el dueño prueba una
sesión real, turns/min.
