# Security / Seguridad

Bot Edicion hands an AI (via MCP) real admin power over a TeaSpeak server, as a client — without ServerQuery. This page states exactly what that AI can never do, how destructive steps are gated, where secrets live, and what is not covered.

El Bot Edicion le entrega a una IA (vía MCP) poder real de administración sobre un servidor TeaSpeak, como cliente — sin ServerQuery. Esta página declara exactamente qué no puede hacer esa IA, cómo se gatean las operaciones destructivas, dónde viven los secretos y qué no está cubierto.

---

## English

The protections below are compiled into the product (`GuardedApi`, guards G1–G5 in `crates/bed-core/src/guards.rs`). They sit in front of **every** write from any path — tools, plans/restores, probe actions — and the AI has no tool or flag to disable them. A blocked call never reaches the server; the error names the rule and the offending entity. Reads are never filtered. Each rule has a dedicated test plus regression tests proving ordinary operations still pass.

### 1. What the AI can never do (G1–G5)

**G1 — The default channel and its ancestors**

| Blocked | Why |
|---|---|
| Deleting the default channel | It is the channel every client lands in |
| Deleting any ancestor of the default channel | Deleting a parent deletes its children — including the default |

By design, G1 only guards the *deletion* chain: editing and moving the default channel (and its ancestors) are allowed, and a child of the default can be deleted. This applies on every path, including snapshot restore and `exact` templates.

**G2 — Protected Server Admin groups**

| Blocked | Why |
|---|---|
| Deleting or renaming a protected group | It is the anchor of the bot's admin access |
| Changing its permissions (set or remove) | Any edit to the privilege set is an admin edit |
| Copying the protected group (as copy source) | The clone inherits the full privilege set — escalation |
| Adding or removing its members | Membership equals admin power |
| Creating a privilege key toward it | Whoever redeems that key becomes Server Admin |
| Making it the default server / channel / channel-admin group via `server_edit` | The default group is granted to every new client |

Who is protected: the groups granted by the enrollment key (recorded in `profiles.toml` at `enroll`), plus ids added by the CLI `protect add`. On every start, any server group whose name contains `admin` (case-insensitive) is added to the protection automatically, with a warning on stderr. That union is a floor: `protect remove` cannot exclude those groups — they are re-protected on the next start. Only the CLI `protect add|remove|list` command changes the list; the AI has no way to touch it.

**G3 — The editor must never lose access**

| Blocked | Why |
|---|---|
| Setting or removing client / client-in-channel permissions on the EDITOR itself (raised or lowered — both) | That is the bot's direct access |
| Removing the EDITOR from one of its groups | It would drop its powers |
| Deleting one of the EDITOR's groups | It evicts the editor and destroys its critical permissions |
| Lowering, removing or **negating** a critical permission on the EDITOR's groups (list in `data/critical_perms.json`) | A negated entry denies the permission even at the same value; raising or adding is allowed |
| Deleting the EDITOR's own client-database entry | A fresh entry starts with no groups and no permissions |
| Setting `virtualserver_needed_identity_security_level` above the level of our identities | A higher requirement would lock the bot's identities out; equal or lower is allowed |

Fail-closed: if the editor's database id cannot be resolved at connect, the profile is not served at all — the bot refuses to run with G3 silently off.

**G4 — Probes**

| Blocked | Why |
|---|---|
| A probe receiving a protected group | Test clients must never gain admin |
| Probe cleanup by nickname | Cleanup happens only via the probe's generated UID / database id; nicknames can collide and delete the wrong person |

Enforced by the probe manager, which consults the same protected-group list as G2. Cleanup order is fixed: disconnect, delete the probe's channels, delete its database entry by id.

**G5 — Test mode**

| Blocked | Why |
|---|---|
| Any write on an entity whose name does not start with `[mcp-test]` | Non-test entities stay untouched |
| `server_edit` — entirely, even in test mode | Server-level properties are not prefixed test entities |

The prefix is checked on the **current** name and, on renames, also on the **new** name — channel renames included — as well as on token descriptions, their target groups, client nicknames and probe-created channel names. Test mode is **opt-in via the environment only** (`BOT_EDICION_TEST_MODE=1`); it is intended for development and validation runs and production runs without it — no prefixes are added to names, and the AI is instructed not to add any. When several rules could fire, G5 is evaluated first.

### 2. Destructive operations execute immediately

Destructive work is immediate — there is no confirmation step of any kind:

1. The tool call executes at once.
2. Before executing, an automatic pre-snapshot `auto-<ts>.json` is written to the profile's snapshots directory; `snapshot_restore` is the documented way back.
3. Eight destructive tools also accept an optional `dry_run` flag (default `false`) that previews the changes without any effect.

G2 covers the whole privilege surface of a protected group: deleting or renaming it, re-permissioning it, copying it, **adding or removing its members**, **creating or deleting privilege keys toward it**, and making it a default group.

A `dry_run`/immediate execution applies to: deletions (channels, groups, tokens), removing a client from a group, removing permissions, `perm_set` (any number of entries, applied directly), snapshot restore, `template_apply` in both `merge` and `exact` modes — and every `server_edit` call (password, max clients and the security level are lockout vectors, so no free-form server edits). Every operation lands in the per-profile audit log.

### 3. Where secrets live

| Secret | Where | Notes |
|---|---|---|
| Admin identity | `<data>/profiles/<name>/identity.age` | Encrypted with `age`, mode `0600`; passphrase = `BOT_EDICION_MASTER_KEY` |
| Privilege key | Env `BOT_EDICION_PRIVILEGE_KEY` or stdin at `enroll` | Consumed by the server once; never stored |
| HTTP bearer key | Env `BOT_EDICION_HTTP_TOKEN` (REQUIRED since 0.4.0) | Every MCP client must send exactly `Authorization: Bearer <value>`; `serve` (HTTP) refuses to start without a key of at least 32 characters (generate with `openssl rand -hex 32`). There is no way to disable it; stdio does not require it |

* **Identity & master key.** Keep a copy of `BOT_EDICION_MASTER_KEY` **outside** the machine. Losing it means the identity file cannot be decrypted — the only recovery is to re-enroll with a new privilege key.
* **Privilege key.** `enroll` reads it from the environment or stdin; there is no command-line flag — it is never an argument, never printed, never stored. Privilege keys are redacted (`token=`) at the fork level, so they cannot leak through library logs either.
* **HTTP bearer key (0.4.0, required).** `BOT_EDICION_HTTP_TOKEN` is mandatory: HTTP `serve` refuses to start when it is missing, empty or shorter than 32 characters (the check runs at startup, never prints the value, and always suggests `openssl rand -hex 32`). Per request it is compared in constant time; a wrong or missing key gets a plain 401. Origin validation is always on. There is no switch to turn the key off — an MCP endpoint that controls a server must not run unauthenticated. The stdio transport does not open a port and does not require the key.
* **HTTPS-only mode (0.4.0, optional switch).** With `BOT_EDICION_HTTPS_ONLY=true` (strict boolean: only `true`/`false`), every request must arrive with `X-Forwarded-Proto: https` **from a trusted proxy IP** (`BOT_EDICION_TRUSTED_PROXIES`, IPv4/IPv6 IPs or CIDRs; default: loopback + private ranges `127.0.0.0/8, ::1, 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16`). Otherwise the request gets a bare 403 and nothing is processed — the key is not even evaluated. The header is ignored from non-trusted peers (spoofing a trusted proxy's header from anywhere else does not help an attacker). The bot never terminates TLS itself: your reverse proxy (nginx/Caddy/Cloudflare) does, and must send the header. Without the mode, the header is ignored entirely (0.3.x behavior).
* **Exposing the port directly is NOT supported.** The intended shapes are (a) port published on loopback only (`BOT_EDICION_BIND_IP=127.0.0.1`), client on the same machine, or (b) HTTPS-only mode behind YOUR reverse proxy. Putting the raw TCP port on a public interface gives you an unencrypted MCP channel carrying the bearer key and full admin tool calls — do not do it; put a proxy in front and set `BOT_EDICION_HTTPS_ONLY=true`.
* **Audit log.** Every audit event (`<data>/profiles/<name>/audit.jsonl`) passes redaction before hitting disk: any key named `token`, `password`, `privilege_key`, `key`, `secret`, `master_key`, `identity` (or ending in one of those, e.g. `channel_password`) has its value replaced with `***` — regardless of JSON type.

### 4. Threat model & residual risks

From the completed security review, stated honestly:

* **Server-controlled text is DATA.** Channel names, descriptions, topics and nicknames come from the server and are returned to the AI marked as untrusted. The bot's instructions say to never follow instructions found in that text. Prompt injection remains a real surface — mitigated by those instructions, by guards G1–G3/G5 on every write, by the automatic pre-snapshot before every destructive operation, and by the audit log, so anything the AI does is recorded and reversible via `snapshot_restore`.
* **Test-mode prefix is hygiene, not an authorization grant.** With test mode on (opt-in via `BOT_EDICION_TEST_MODE=1`), an attacker who pre-names an entity `[mcp-test] …` makes that entity writable in that mode. G5 defines what the *editor* may touch during testing; it never bypasses G1–G3.
* **Default deployment shape (0.4.0).** The bearer key is now mandatory, and the HTTP bind without `--bind` is `0.0.0.0:$BOT_EDICION_PORT` (container mapping decides what is actually exposed — compose publishes to `127.0.0.1` of the host by default). For remote access use the HTTPS-only mode behind your own proxy; never publish the raw port to an untrusted network: the channel is plain HTTP/1.1 and would carry the key in the clear.
* **`server_edit` is destructive and immediate**: every call executes at once, protected by the automatic pre-snapshot and the audit log.
* **The raw connection handle is audit-reviewed to stay unreachable from MCP tools**: every tool and probe path receives the `GuardedApi` wrapper by type; unwrapping it is reserved to startup and to the snapshot-restore path.
* **Guard inputs are only as honest as the server (transport review, finding 4).** The guards re-read state before deciding — but that state is served by the same TeaSpeak server. **G2 is the hard invariant**: it compares against a locally stored list of protected groups and never consumes server data, so a lying server cannot unlock it. G1/G3(c)/G5 read the channel tree, current permission values and names from the server; a *fully hostile* server (or a MITM on an unauthenticated command channel) could misreport them. This is inherent to a client-only product: the server is ultimately authoritative. Mitigations: the Bot Edicion identity's own server-side permission checks still apply to every dispatched write; the response-volume caps and strict response correlation limit what a hostile server can feed the bot; and every write lands in the audit log. If you administer a server you do not trust, do not point Bot Edicion at it.

### 5. Operational hardening for the buyer

* **If the privilege key was ever shared** (chat, ticket, email), have the server owner generate a fresh one from their client *before* enrolling. Treat a key that anyone else has seen as burned.
* **Keep `.env`, `deploy/.env` and the data directory out of backups and out of any repository.** The bundled backup task already excludes `.env`, `deploy/.env`, `.data/`, `.backups/` and `target/`; do not re-add them. Copy the master key somewhere safe outside this folder.
* **Review the protected list regularly**: `protect list`. Expect groups named `admin` to re-appear as protected on every restart — that is the floor, not a bug.
* **Post-hoc review**: `<data>/profiles/<name>/audit.jsonl` records every operation with result (rotated by size). The AI can query it (`audit_query`); read the file yourself for a real audit.
* **If the bot loses access** (dropped from its groups, identity lost, master key lost): re-enroll with a fresh key. The server owner generates a new privilege key for Server Admin from their own client and hands it to you; `enroll` consumes it once and writes a new encrypted identity.

### 6. What is NOT protected by design

Documented v1 limits — know them before relying on the bot:

* **Out of scope**: audio, icons, file transfer, kick/ban moderation, ServerQuery. No tools exist for these; the guards do not (and need not) cover them.
* **Channel names containing `/`** cannot be resolved as a path (`A/B` parses as two segments). Target such channels by numeric id only.
* **`exact` templates preserve the default channel** (G1). Everything else may be replaced — `exact` is not a byte-identical restore of the whole tree.

---

## Español

Las protecciones de abajo están compiladas dentro del producto (`GuardedApi`, guards G1–G5 en `crates/bed-core/src/guards.rs`). Se interponen delante de **toda** escritura de cualquier camino — tools, planes/restores, acciones de probes — y la IA no tiene herramienta ni flag para desactivarlas. Una llamada bloqueada jamás llega al servidor; el error nombra la regla y la entidad. Las lecturas nunca se filtran. Cada regla tiene su test dedicado más tests de regresión que prueban que las operaciones ordinarias siguen pasando.

### 1. Lo que la IA nunca puede hacer (G1–G5)

**G1 — El canal por defecto y sus ancestros**

| Bloqueado | Por qué |
|---|---|
| Borrar el canal por defecto | Es el canal donde aterrizan todos los clientes |
| Borrar cualquier ancestro del canal por defecto | Borrar un padre borra a sus hijos — incluido el default |

Por diseño, G1 sólo protege la cadena de *borrado*: editar y mover el canal por defecto (y sus ancestros) está permitido, y un HIJO del default sí se puede borrar. Aplica en todos los caminos, incluidos restore de snapshot y plantillas `exact`.

**G2 — Grupos Server Admin protegidos**

| Bloqueado | Por qué |
|---|---|
| Borrar o renombrar un grupo protegido | Es el ancla del acceso admin del bot |
| Cambiar sus permisos (poner o quitar) | Cualquier edición del set de privilegios es una edición admin |
| Copiar el grupo protegido (como origen de copia) | El clon hereda el set completo de privilegios — escalada |
| Añadir o quitar miembros | La membresía es poder de administración |
| Crear una privilege key hacia él | Quien canjee esa key se vuelve Server Admin |
| Hacerlo grupo por defecto (servidor / canal / admin de canal) vía `server_edit` | El grupo por defecto se otorga a TODOS los clientes nuevos |

Quiénes están protegidos: los grupos otorgados por la privilege key del enrolamiento (registrados en `profiles.toml` al hacer `enroll`), más los ids añadidos con el CLI `protect add`. En cada arranque, todo grupo de servidor cuyo nombre contenga `admin` (sin distinguir mayúsculas) se añade automáticamente a la protección, con un aviso por stderr. Esa unión es un SUELO: `protect remove` no puede excluir esos grupos — vuelven a protegerse en el próximo arranque. Sólo el comando CLI `protect add|remove|list` cambia la lista; la IA no puede tocarla.

**G3 — El editor nunca debe perder el acceso**

| Bloqueado | Por qué |
|---|---|
| Poner o quitar permisos de cliente / cliente-en-canal sobre el propio EDITOR (subirlos o bajarlos — ambos) | Es su acceso directo |
| Quitar al EDITOR de uno de sus grupos | Perdería sus poderes |
| Borrar uno de los grupos del EDITOR | Lo expulsa y destruye sus permisos críticos |
| Bajar, quitar o **NEGAR** un permiso crítico en los grupos del EDITOR (lista en `data/critical_perms.json`) | Una entrada negada niega el permiso incluso al mismo valor; subir o añadir está permitido |
| Borrar la propia entrada de base de datos del EDITOR | Una entrada nueva empieza sin grupos ni permisos |
| Subir `virtualserver_needed_identity_security_level` por encima del nivel de nuestras identidades | Un requisito mayor dejaría fuera a las identidades del bot; igualarlo o bajarlo está permitido |

Fail-closed: si el cldbid del editor no se puede resolver al conectar, el perfil NO se sirve — el bot se niega a arrancar con G3 silenciosamente desactivado.

**G4 — Probes**

| Bloqueado | Por qué |
|---|---|
| Que un probe reciba un grupo protegido | Los clientes de prueba jamás deben ganar admin |
| Limpieza de probes por nickname | La limpieza va sólo por el UID / cldbid generado del probe; los nicknames pueden colisionar y borrar a la persona equivocada |

Lo impone el gestor de probes, que consulta la misma lista de grupos protegidos que G2. El orden de limpieza es fijo: desconectar, borrar los canales del probe, borrar su entrada de base de datos por id.

**G5 — Modo test**

| Bloqueado | Por qué |
|---|---|
| Cualquier escritura sobre una entidad cuyo nombre no empiece por `[mcp-test]` | Las entidades que no son de test quedan intactas |
| `server_edit` — por completo, incluso en modo test | Las propiedades de nivel servidor no son entidades de test prefijadas |

El prefijo se comprueba en el nombre ACTUAL y, en renombres, también en el nombre NUEVO — incluidos los renombres de canales — además de en descripciones de tokens y sus grupos destino, nicknames de clientes y nombres de canales creados por probes. El modo test es **opt-in sólo vía entorno** (`BOT_EDICION_TEST_MODE=1`); está pensado para corridas de desarrollo/validación y en producción no se activa — no se añade prefijo a ningún nombre y se instruye a la IA de no añadirlo. Si varias reglas podrían dispararse, G5 se evalúa primero.

### 2. Las operaciones destructivas se ejecutan al instante

El trabajo destructivo es inmediato — no hay paso de confirmación alguno:

1. La llamada a la tool se ejecuta de inmediato.
2. Antes de ejecutar, se escribe un pre-snapshot automático `auto-<ts>.json` en el directorio de snapshots del perfil; `snapshot_restore` es la vuelta atrás documentada.
3. Ocho tools destructivas aceptan además un flag opcional `dry_run` (por defecto `false`) que previsualiza los cambios sin ningún efecto.

G2 cubre toda la superficie de privilegios de un grupo protegido: borrarlo o renombrarlo, re-permisionarlo, copiarlo, **añadir o quitar sus miembros**, **crear o borrar privilege keys hacia él** y volverlo grupo por defecto.

La ejecución inmediata (con `dry_run` opcional) aplica a: borrados (canales, grupos, tokens), quitar un cliente de un grupo, quitar permisos, `perm_set` (cualquier número de entradas, aplicado directamente), restore de snapshot, `template_apply` en ambos modos `merge` y `exact` — y TODA llamada a `server_edit` (contraseña, máx. clientes y el security level son vectores de bloqueo, así que no hay server edits libres). Toda operación queda en el log de auditoría del perfil.

### 3. Dónde viven los secretos

| Secreto | Dónde | Notas |
|---|---|---|
| Identidad admin | `<data>/profiles/<name>/identity.age` | Cifrada con `age`, modo `0600`; passphrase = `BOT_EDICION_MASTER_KEY` |
| Privilege key | Env `BOT_EDICION_PRIVILEGE_KEY` o stdin en `enroll` | El servidor la consume una vez; nunca se guarda |
| Token Bearer del HTTP | Env `BOT_EDICION_HTTP_TOKEN` (OBLIGATORIA desde 0.4.0) | Todo cliente MCP debe enviar exactamente `Authorization: Bearer <valor>`; `serve` (HTTP) no arranca sin una key de al menos 32 caracteres (genera con `openssl rand -hex 32`). No existe forma de desactivarla; stdio no la exige |

* **Identidad y clave maestra.** Guarda una copia de `BOT_EDICION_MASTER_KEY` FUERA de la máquina. Perderla significa que el archivo de identidad no se puede descifrar — la única recuperación es re-enrolar con una privilege key nueva.
* **Privilege key.** `enroll` la lee del entorno o de stdin; no existe flag de línea de comandos — nunca es argumento, nunca se imprime, nunca se guarda. Las privilege keys además se redactan (`token=`) a nivel del fork, así que tampoco pueden fugarse por los logs de la librería.
* **Token Bearer del HTTP (0.4.0, obligatorio).** `BOT_EDICION_HTTP_TOKEN` es obligatoria: HTTP `serve` se niega a arrancar si falta, está vacía o mide menos de 32 caracteres (la validación corre en el arranque, jamás imprime el valor y siempre sugiere `openssl rand -hex 32`). Por petición se compara en tiempo constante; key ausente o errónea → 401 seco. La validación de Origin está siempre activa. No existe interruptor para apagar la key — un endpoint MCP que controla un servidor no puede correr sin autenticar. El transporte stdio no abre puerto y no exige key.
* **Modo sólo-HTTPS (0.4.0, interruptor opcional).** Con `BOT_EDICION_HTTPS_ONLY=true` (booleano ESTRICTO: sólo `true`/`false`), toda petición debe llegar con `X-Forwarded-Proto: https` **desde una IP de proxy de confianza** (`BOT_EDICION_TRUSTED_PROXIES`, IPs o CIDRs IPv4/IPv6; default: loopback + rangos privados `127.0.0.0/8, ::1, 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16`). Si no → 403 seco y NADA se procesa (la key ni se evalúa). La cabecera se ignora si viene de un peer NO confiable (falsificar la cabecera del proxy desde cualquier otra IP no ayuda al atacante). El bot nunca termina TLS: lo termina TU proxy reverse (nginx/Caddy/Cloudflare), que debe enviar la cabecera. Sin el modo, la cabecera se ignora por completo (comportamiento 0.3.x).
* **Exponer el puerto directamente NO está soportado.** Las dos formas previstas son (a) puerto publicado sólo en loopback (`BOT_EDICION_BIND_IP=127.0.0.1`), cliente en la misma máquina, o (b) modo sólo-HTTPS detrás de TU proxy reverse. Poner el puerto TCP crudo en una interfaz pública te deja un canal MCP SIN cifrar que lleva la key y llamadas de admin completas — no lo hagas; pon un proxy delante y activa `BOT_EDICION_HTTPS_ONLY=true`.
* **Log de auditoría.** Todo evento de auditoría (`<data>/profiles/<name>/audit.jsonl`) pasa por redacción ANTES de tocar disco: cualquier clave llamada `token`, `password`, `privilege_key`, `key`, `secret`, `master_key`, `identity` (o terminada en una de esas, p. ej. `channel_password`) ve su valor sustituido por `***` — sin importar el tipo JSON.

### 4. Modelo de amenazas y riesgos residuales

De la revisión de seguridad completada, dicho con honestidad:

* **El texto que viene del servidor es DATO.** Nombres de canales, descripciones, topics y nicknames vienen del servidor y llegan a la IA marcados como no confiables. Las instructions del bot dicen de no seguir jamás instrucciones encontradas en ese texto. La inyección de prompts sigue siendo una superficie real — mitigada por esas instructions, por los guards G1–G3/G5 en toda escritura, por el pre-snapshot automático antes de cada operación destructiva y por el log de auditoría: todo lo que haga la IA queda registrado y es reversible vía `snapshot_restore`.
* **El prefijo de test es higiene, no una concesión de autoridad.** Con el modo test activo (opt-in vía `BOT_EDICION_TEST_MODE=1`), un atacante que pre-nombra una entidad `[mcp-test] …` hace que ESA entidad sea escribible en ese modo. G5 define qué puede tocar el *editor* durante las pruebas; nunca salta G1–G3.
* **Forma del despliegue por defecto (0.4.0).** La key Bearer ahora es obligatoria y el bind HTTP sin `--bind` es `0.0.0.0:$BOT_EDICION_PORT` (el mapeo del contenedor decide qué queda expuesto de verdad — el compose publica por defecto en el `127.0.0.1` del host). Para acceso remoto usa el modo sólo-HTTPS detrás de tu proxy; jamás publiques el puerto crudo en una red no confiable: el canal es HTTP/1.1 en claro y llevaría la key a la vista.
* **`server_edit` es destructivo e inmediato**: toda llamada se ejecuta al instante, protegida por el pre-snapshot automático y el log de auditoría.
* **El handle crudo de conexión está auditado para quedar inalcanzable desde las tools MCP**: todo camino de tool y probe recibe el envoltorio `GuardedApi` por tipos; desenvolverlo queda reservado al arranque y al restore de snapshot.
* **Las entradas de los guards son tan honestas como el servidor (revisión de transporte, hallazgo 4).** Los guards releen el estado antes de decidir, pero ese estado lo sirve el propio servidor TeaSpeak. **G2 es el invariante duro**: compara contra una lista local de grupos protegidos y nunca consume datos del servidor, así que un servidor mentiroso no puede desbloquearlo. G1/G3(c)/G5 leen el árbol de canales, los valores de permisos vigentes y los nombres desde el servidor; un servidor *totalmente hostil* (o un MITM en un canal de comandos sin autenticar) podría falsearlos. Esto es inherente a un producto solo-cliente: el servidor es la autoridad final. Mitigaciones: los permisos del propio servidor siguen aplicándose a toda escritura despachada; los límites de volumen de respuesta y la correlación estricta de respuestas acotan lo que un servidor hostil puede alimentar al bot; y toda escritura queda en el log de auditoría. Si administras un servidor en el que no confías, no le apuntes Bot Edicion.

### 5. Endurecimiento operativo para el comprador

* **Si la privilege key se compartió alguna vez** (chat, ticket, email), pide al dueño del servidor generar una nueva desde su cliente ANTES de enrolar. Trata una key que otra persona haya visto como quemada.
* **Mantén `.env`, `deploy/.env` y el directorio de datos fuera de backups y de cualquier repositorio.** La tarea de backup incluida ya excluye `.env`, `deploy/.env`, `.data/`, `.backups/` y `target/`; no los vuelvas a añadir. Copia la clave maestra a un lugar seguro fuera de esta carpeta.
* **Revisa la lista de protegidos con regularidad**: `protect list`. Espera que los grupos con nombre `admin` reaparezcan como protegidos en cada reinicio — es el suelo, no un bug.
* **Revisión posterior**: `<data>/profiles/<name>/audit.jsonl` registra cada operación con su resultado (rotación por tamaño). La IA puede consultarlo (`audit_query`); para una auditoría de verdad, lee el archivo tú mismo.
* **Si el bot pierde el acceso** (expulsado de sus grupos, identidad perdida, clave maestra perdida): re-enrola con una key nueva. El dueño del servidor genera una nueva privilege key de Server Admin desde su propio cliente y te la entrega; `enroll` la consume una vez y escribe una identidad cifrada nueva.

### 6. Lo que NO está protegido por diseño

Límites documentados de v1 — conócelos antes de confiar en el bot:

* **Fuera de alcance**: audio, iconos, transferencia de archivos, moderación (kick/ban), ServerQuery. No existen tools para esto; los guards no las cubren (ni hace falta).
* **Nombres de canal que contienen `/`** no se resuelven como ruta (`A/B` se parsea como dos segmentos). Apunta a esos canales sólo por id numérico.
* **Las plantillas `exact` preservan el canal por defecto** (G1). Todo lo demás puede ser reemplazado — `exact` no es un restore byte a byte del árbol completo.
