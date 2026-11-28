# Bot Edicion — admin MCP for TeaSpeak / MCP de administración para TeaSpeak

Bot Edicion runs on your own machine (Docker) and connects to a TeaSpeak
server **as a regular client over UDP** — no ServerQuery, no server plugin.
It exposes an MCP endpoint (Streamable HTTP on `http://127.0.0.1:8765/mcp`,
ALWAYS protected by a mandatory `Authorization: Bearer` key) that lets an AI
client administer the server: channels,
groups, the 5 permission levels, privilege keys, snapshots/templates, and
permission testing with throwaway probe clients. Fixed guard rails G1–G5
compiled into the binary always protect the server and the bot's own access.

Bot Edicion corre en tu propia máquina (Docker) y se conecta a un servidor
TeaSpeak **como cliente normal por UDP** — sin ServerQuery, sin plugins en el
servidor. Expone un endpoint MCP (Streamable HTTP en
`http://127.0.0.1:8765/mcp`, SIEMPRE protegido con una key
`Authorization: Bearer` obligatoria) que deja a un cliente de
IA administrar el servidor: canales, grupos, los 5 niveles de permisos,
privilege keys, snapshots/plantillas y pruebas de permisos con clientes probe
desechables. Las protecciones fijas G1–G5 compiladas en el binario siempre
protegen el servidor y el acceso del propio bot.

*This document is bilingual: English first, full Spanish mirror below.*
*Este documento es bilingüe: inglés primero, espejo completo en español debajo.*

---

## English

### 1. Requirements

* **Docker** (Docker Engine on Linux, Docker Desktop on Windows/macOS). Linux
  only image (`linux/amd64`).
* **A TeaSpeak server you administer** — reachable from this machine over
  UDP, and the ability to create a privilege key for the **Server Admin**
  server group from your own TeaSpeak/TS3 client (Tools → Server Groups →
  right-click group → "Create Privilege Key", or your server's equivalent).
* **One single-use Server Admin privilege key**, used exactly once during
  `enroll` (step 3). It is never stored, never printed, never sent to the AI.

### 2. Install

Load the image you received and prepare a folder:

```bash
docker load -i bot-edicion-<version>-image.tar.gz
mkdir bot-edicion && cd bot-edicion     # any folder, keeps the ./data below
cp compose.yaml .env.example .
```

Since 0.4.0 the `.env` file is **REQUIRED**: the service refuses to start
without it, because `BOT_EDICION_HTTP_TOKEN` (the bearer key of the MCP
endpoint) is mandatory. Copy the example, generate a key and set it:

```bash
cp .env.example .env && chmod 600 .env
# generate the bearer key (keep a copy OUTSIDE this machine before you continue)
openssl rand -hex 32
```

```dotenv
BOT_EDICION_HTTP_TOKEN=<the 64 hex chars from openssl>
```

While you are in `.env`, optionally pin the age master key yourself
(recommended — the env wins over the auto-generated `data/master.key`):

```dotenv
BOT_EDICION_MASTER_KEY=<another openssl rand -hex 32 value>
```

> Losing the master key loses the admin identity. The only recovery is
> re-enrolling with a **new** privilege key. If you encrypted identities
> with an old `.env` value, keep that `.env` (or copy its value into
> `data/master.key`) — deleting both makes the identity undecryptable.
> Copy the value somewhere safe outside this machine now.
> The `BOT_EDICION_HTTP_TOKEN` key controls the server through MCP: treat
> it like a password too (`chmod 600 .env`, never in backups/repos — the
> bundled `cargo xtask backup` already excludes `.env` and `deploy/.env`).

Linux note (Docker Engine): the container runs as a non-root user
(uid 65532) and writes only to `./data`; create it with the right owner
before the first start:

```bash
mkdir data && chown 65532:65532 data
```

Start and check health:

```bash
docker compose up -d
docker compose ps      # STATUS should end in "(healthy)"
```

The container listens only on `127.0.0.1:8765` of your machine — the MCP
client and the bot run on the same host by design.

### 3. Enroll (grant the bot its admin identity)

You need the fresh, unused Server Admin privilege key. The easiest way
since 0.3.0: ask your AI client to call the `server_connect` tool with
your server's address — for a NEW server it requires the
`privilege_key` argument (paste it into the chat when the AI asks; it is
consumed once and never stored, logged or shown again):

```json
{"host": "<server-ip>", "port": 9987, "privilege_key": "<the key>",
 "name": "principal"}
```

The CLI alternative (same result, key asked on stdin):

```bash
docker compose run --rm -it bot-edicion enroll \
  --profile principal --host <server-ip> --port <udp-port>
```

* Replace `<server-ip>` / `<udp-port>` with your server's address (UDP
  port is usually `9987`).
* The CLI privilege key is asked **on stdin** — paste it and press Enter.
  It is never a command-line argument (it would leak into shell history),
  never printed, never stored. Alternatively, temporarily set
  `BOT_EDICION_PRIVILEGE_KEY=<key>` in `.env` and **remove the line right
  after enroll** (this env is CLI-only: `server_connect` takes the key as
  an argument, do not set it here for `serve`).
* The key is **single-use**: the server consumes it on first use. If enroll
  fails midway, ask the server owner (or yourself) to generate a fresh key.

What success looks like:

```
== enrolamiento OK ==
  perfil:            principal (<host>:<port>, modo usado Teaspeak)
  grupos otorgados:  ... (the Server Admin groups the key granted)
  protegidos G2:     [...] (only modifiable via CLI)
  identidad cifrada: /data/profiles/principal/identity.age (age, 0600)
  perfiles:          /data/profiles.toml
```

The identity (encrypted with your master key) now lives in `./data`. The
enrollment double-connects, consumes the key, verifies the granted groups
persisted after reconnect, and records those groups as **protected (G2)**.

### 4. Authentication (mandatory) and HTTPS-only mode

Since 0.4.0 the HTTP endpoint ALWAYS requires authentication: every client
must send exactly `Authorization: Bearer <value>` with the key from
`BOT_EDICION_HTTP_TOKEN` in `.env` (at least 32 characters — the server
refuses to start without one; `openssl rand -hex 32` generates it). The
value never appears in logs, errors, audit or the startup banner. Anyone
holding it can control the server through the MCP tools — treat it like a
password. Origin validation is always on regardless.

**HTTPS-only mode (remote access).** If your MCP client runs on a DIFFERENT
machine, do not expose the raw port: put YOUR reverse proxy in front
(terminating TLS — the bot never does TLS itself) and set in `.env`:

```dotenv
BOT_EDICION_HTTPS_ONLY=true
BOT_EDICION_TRUSTED_PROXIES=<your proxy IPs/CIDRs>   # optional, see below
```

With it on, every request must arrive with `X-Forwarded-Proto: https`
**from a trusted proxy IP** (`BOT_EDICION_TRUSTED_PROXIES`, comma-separated
IPv4/IPv6 IPs or CIDRs; default `127.0.0.0/8, ::1, 10.0.0.0/8,
172.16.0.0/12, 192.168.0.0/16` — loopback + private ranges, which covers a
proxy on the same machine or the container's private network). Anything
else gets a bare `403` ("HTTPS required") and nothing is processed — a
spoofed header from a non-trusted IP gets the same 403. An unparseable
value refuses startup. With `false` (default) the header is ignored
entirely.

Proxies that send the header:

* **nginx** — add `proxy_set_header X-Forwarded-Proto $scheme;` to your
  `location` (plus the usual `proxy_pass http://127.0.0.1:8765;` and a
  `proxy_set_header Host $host;`).
* **Caddy** — sends `X-Forwarded-Proto` automatically on `reverse_proxy`.
* **Cloudflare Tunnel / CDN** — sends it automatically.

Publish the port only on an interface your proxy reaches:
`BOT_EDICION_BIND_IP=127.0.0.1` for a local proxy (default), or the
private interface IP for a network proxy. `BOT_EDICION_BIND_IP` is
compose-only — the binary never reads it.

### 5. Connect your AI client

URL for every HTTP client: `http://127.0.0.1:8765/mcp` (local) or your
public HTTPS URL `https://<tu-dominio>/mcp` behind the proxy (HTTPS-only
mode, step 4). The port is `BOT_EDICION_PORT` (default 8765).
Header: ALWAYS `Authorization: Bearer <value>` with your
`BOT_EDICION_HTTP_TOKEN` key (mandatory since 0.4.0). Behind your proxy
the client needs nothing else — the proxy adds `X-Forwarded-Proto: https`.

**Claude Desktop** — `claude_desktop_config.json` (Settings → Developer →
Edit Config), *native HTTP MCP*:

```json
{
  "mcpServers": {
    "bot-edicion": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp",
      "headers": { "Authorization": "Bearer <tu key / your key>" }
    }
  }
}
```

If your Claude Desktop version has no native HTTP MCP support, bridge with
`mcp-remote` instead (needs Node.js):

```json
{
  "mcpServers": {
    "bot-edicion": {
      "command": "npx",
      "args": [
        "-y", "mcp-remote",
        "http://127.0.0.1:8765/mcp",
        "--header", "Authorization: Bearer <tu key / your key>"
      ]
    }
  }
}
```

**Claude Code** (terminal):

```bash
claude mcp add --transport http bot-edicion http://127.0.0.1:8765/mcp \
  --header "Authorization: Bearer <tu key / your key>"
```

**Cursor** — `~/.cursor/mcp.json` (or the project's `.cursor/mcp.json`):

```json
{
  "mcpServers": {
    "bot-edicion": {
      "url": "http://127.0.0.1:8765/mcp",
      "headers": { "Authorization": "Bearer <tu key / your key>" }
    }
  }
}
```

**VS Code** — `.vscode/mcp.json` (MCP: servers entry):

```json
{
  "servers": {
    "bot-edicion": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp",
      "headers": { "Authorization": "Bearer <tu key / your key>" }
    }
  }
}
```

**Any other client (generic Streamable HTTP):** endpoint
`http://127.0.0.1:8765/mcp`, transport *Streamable HTTP*, and the
`Authorization: Bearer` header is ALWAYS required (mandatory key — step 4).
For example with the MCP Inspector:

```bash
npx @modelcontextprotocol/inspector \
  --cli http://127.0.0.1:8765/mcp --transport http \
  --header "Authorization: Bearer <tu key / your key>"
```

**stdio alternative** — for clients that only speak stdio MCP, skip the
HTTP server entirely:

```bash
docker compose run --rm -i bot-edicion serve --stdio
```

Point your client's `command` at this (the MCP protocol flows over
stdin/stdout). Note the `-i` (interactive stdin) — without it the client
cannot talk to the process. Web clients also send an `Origin` header:
loopback origins are already allowed; extra ones can be added with
`BOT_EDICION_ALLOWED_ORIGINS` in `.env`.

### 6. First session (quickstart)

Ask your AI client, in order — this exercises status, catalog and a real
probe. Replace the group/channel names with ones that exist on your server.

**English prompt:**

> Call `connection_status` and tell me the server version, the editor's
> database id and its groups. Then call `permissions_search` with text
> "create channel" and show me the exact permission names found. Finally,
> create a test channel named `Test Lobby` under `Lobby` with
> `channel_create`, then verify a guest client cannot delete it:
> `probe_run` with one case named "guest-delete", as_server_groups `[]`,
> actions `[{ "join_channel": { "path": "Lobby/Test Lobby" } },
> { "delete_channel": { "path": "Lobby/Test Lobby" } }]` and expect
> `["allowed", "denied"]`. Explain the rendered table.

**Spanish prompt:**

> Llama a `connection_status` y dime la versión del servidor, el id de base
> de datos del editor y sus grupos. Después llama a `permissions_search`
> con texto "create channel" y muéstrame los nombres exactos de permisos
> que encuentre. Por último, crea un canal de prueba llamado
> `Test Lobby` bajo `Lobby` con `channel_create`, y verifica que un
> invitado no pueda borrarlo: `probe_run` con un caso llamado
> "guest-delete", as_server_groups `[]`, acciones
> `[{ "join_channel": { "path": "Lobby/Test Lobby" } },
> { "delete_channel": { "path": "Lobby/Test Lobby" } }]` y expect
> `["allowed", "denied"]`. Explica la tabla `rendered`.

If `connection_status` shows `Connecting`/`Reconnecting` instead of a
steady state, or a call errors out with an UDP/connect message, see
[troubleshooting.md](troubleshooting.md).

### 7. Security summary

Three lines first:

1. **The AI cannot disable protections.** Guards G1–G5 are compiled in and
   sit in front of every write from every path (tools, restores, probes);
   a blocked call never reaches the server.
2. **Destructive operations execute immediately — but safely.** Deletions,
   permission removals, restores, templates and every `server_edit` run at
   once; before executing, an automatic pre-snapshot (`auto-<ts>.json`) is
   written, and `snapshot_restore` is the documented way back. Use the
   optional `dry_run` flag to preview without effects.
3. **Secrets stay local.** The privilege key is consumed once and never
   stored; the admin identity is encrypted (`age`) in `./data`; the audit
   log redacts secrets before writing them.

The five fixed rules:

| Rule | In one sentence |
|---|---|
| **G1** | The default channel and any of its ancestors can never be deleted (editing/moving them is allowed). |
| **G2** | The Server Admin groups granted at enroll (plus any group whose name contains "admin") cannot be deleted, renamed, re-permissioned, copied, member-edited, targeted by privilege keys, or made a default group — only the CLI `protect` command manages that list, never the AI. |
| **G3** | The bot can never lock itself out: its own client permissions, its group memberships, its critical permissions and the identity security level can only move in the safe direction; fail-closed if the editor cannot be resolved. |
| **G4** | Probe test clients can never receive a protected group and are cleaned up only by their generated UID (never by nickname). |
| **G5** | Test mode is opt-in via the environment (`BOT_EDICION_TEST_MODE=1`, development/validation runs only): with it on, writes are only allowed on entities whose name starts with `[mcp-test]` — and `server_edit` is blocked entirely. Production runs without it: no prefixes are added to names. |

Destructive flow in one paragraph: a destructive tool call **executes
immediately** (there is no confirmation step of any kind). Before
executing, an automatic pre-snapshot `auto-<ts>.json` is written to the
profile's snapshots directory, so `snapshot_restore` always brings the
server back. Eight destructive tools also accept an optional `dry_run`
flag (default `false`) that previews the changes without any effect.
Every operation lands in the per-profile audit log.

Full security documentation (threat model, residual risks, operational
hardening): available from the seller on request (`docs/security.md`).

### 8. Troubleshooting

Port taken, UDP unreachable, clone errors after rapid restarts, lost master
key, backups, upgrades → see
[troubleshooting.md](troubleshooting.md). The complete tool reference is in
`docs/tools.md` (also available from the seller); your AI client gets the
same knowledge from the server instructions at startup.

---

## Español

### 1. Requisitos

* **Docker** (Docker Engine en Linux, Docker Desktop en Windows/macOS).
  Imagen sólo Linux (`linux/amd64`).
* **Un servidor TeaSpeak que administres** — alcanzable desde esta máquina
  por UDP, y la capacidad de crear una privilege key para el grupo de
  servidor **Server Admin** desde tu propio cliente TeaSpeak/TS3
  (Herramientas → Grupos de Servidor → clic derecho en el grupo → "Create
  Privilege Key", o el equivalente de tu servidor).
* **Una privilege key de Server Admin de UN SOLO USO**, que se consume
  exactamente una vez en el `enroll` (paso 3). Nunca se guarda, nunca se
  imprime, nunca llega a la IA.

### 2. Instalación

Carga la imagen que recibiste y prepara una carpeta:

```bash
docker load -i bot-edicion-<versión>-image.tar.gz
mkdir bot-edicion && cd bot-edicion     # cualquier carpeta; guarda el ./data de abajo
cp compose.yaml .env.example .
```

Desde 0.4.0 el archivo `.env` es **OBLIGATORIO**: el servicio se niega a
arrancar sin él, porque `BOT_EDICION_HTTP_TOKEN` (la key Bearer del
endpoint MCP) es obligatoria. Copia el ejemplo, genera una key y fíjala:

```bash
cp .env.example .env && chmod 600 .env
# genera la key Bearer (guarda una copia FUERA de esta máquina antes de seguir)
openssl rand -hex 32
```

```dotenv
BOT_EDICION_HTTP_TOKEN=<los 64 caracteres hex de openssl>
```

Ya que estás en `.env`, fija también la clave maestra age tú mismo
(recomendado — la env manda sobre la auto-generada `data/master.key`):

```dotenv
BOT_EDICION_MASTER_KEY=<otro valor de openssl rand -hex 32>
```

> Perder la clave maestra = perder la identidad admin. La única recuperación
> es re-enrolar con una privilege key **nueva**. Si cifraste identidades con
> el valor de un `.env` antiguo, conserva ese `.env` (o copia su valor a
> `data/master.key`) — borrar ambos deja la identidad indescifrable. Copia
> el valor a un lugar seguro fuera de esta máquina ahora.
> La key `BOT_EDICION_HTTP_TOKEN` controla el servidor vía MCP: trátala
> como una contraseña también (`chmod 600 .env`, jamás en backups/repos —
> el `cargo xtask backup` incluido ya excluye `.env` y `deploy/.env`).

Nota Linux (Docker Engine): el contenedor corre como usuario sin
privilegios (uid 65532) y sólo escribe en `./data`; créala con el dueño
correcto antes del primer arranque:

```bash
mkdir data && chown 65532:65532 data
```

Arranca y comprueba la salud:

```bash
docker compose up -d
docker compose ps      # STATUS debe terminar en "(healthy)"
```

El contenedor escucha sólo en `127.0.0.1:8765` de tu máquina — el cliente
MCP y el bot corren en el mismo host por diseño.

### 3. Enroll (conceder al bot su identidad admin)

Necesitas la privilege key de Server Admin recién creada y sin usar. La
forma más fácil desde 0.3.0: pide a tu cliente de IA que llame a la tool
`server_connect` con la dirección de tu servidor — para un servidor NUEVO
exige el argumento `privilege_key` (pégasela en el chat cuando la pida; se
consume una vez y jamás se guarda, loguea ni vuelve a mostrarse):

```json
{"host": "<ip-del-servidor>", "port": 9987, "privilege_key": "<la key>",
 "name": "principal"}
```

La alternativa por CLI (mismo resultado, key pedida por stdin):

```bash
docker compose run --rm -it bot-edicion enroll \
  --profile principal --host <ip-del-servidor> --port <puerto-udp>
```

* Sustituye `<ip-del-servidor>` / `<puerto-udp>` por la dirección de tu
  servidor (el puerto UDP suele ser `9987`).
* La privilege key de la CLI se pide **por stdin** — pégala y pulsa Enter.
  Nunca es un argumento de línea de comandos (se filtraría al historial del
  shell), nunca se imprime, nunca se guarda. Alternativamente, fija
  temporalmente `BOT_EDICION_PRIVILEGE_KEY=<key>` en `.env` y **borra la
  línea justo después del enroll** (esa env es SOLO de la CLI:
  `server_connect` recibe la key como argumento, no la pongas aquí para
  `serve`).
* La key es **de un solo uso**: el servidor la consume al usarla. Si el
  enroll falla a mitad, genera una key nueva.

Qué éxito se ve así:

```
== enrolamiento OK ==
  perfil:            principal (<host>:<puerto>, modo usado Teaspeak)
  grupos otorgados:  ... (los grupos Server Admin que otorgó la key)
  protegidos G2:     [...] (solo modificables por CLI)
  identidad cifrada: /data/profiles/principal/identity.age (age, 0600)
  perfiles:          /data/profiles.toml
```

La identidad (cifrada con tu clave maestra) vive ahora en `./data`. El
enroll se conecta dos veces, consume la key, verifica que los grupos
otorgados persistieron tras reconectar y registra esos grupos como
**protegidos (G2)**.

### 4. Autenticación (obligatoria) y modo sólo-HTTPS

Desde 0.4.0 el endpoint HTTP SIEMPRE exige autenticación: todo cliente
debe enviar exactamente `Authorization: Bearer <valor>` con la key de
`BOT_EDICION_HTTP_TOKEN` en `.env` (al menos 32 caracteres — el servidor
no arranca sin una; `openssl rand -hex 32` la genera). El valor jamás
aparece en logs, errores, auditoría ni banner de arranque. Quien la tenga
controla el servidor a través de las tools MCP — trátala como una
contraseña. La validación de Origin está siempre activa, con o sin ella.

**Modo sólo-HTTPS (acceso remoto).** Si tu cliente MCP corre en OTRA
máquina, no expongas el puerto crudo: pon TU proxy reverse delante
(terminando el TLS — el bot nunca hace TLS) y fija en `.env`:

```dotenv
BOT_EDICION_HTTPS_ONLY=true
BOT_EDICION_TRUSTED_PROXIES=<IPs/CIDRs de tu proxy>   # opcional, ver abajo
```

Con él activo, toda petición debe llegar con `X-Forwarded-Proto: https`
**desde una IP de proxy de confianza** (`BOT_EDICION_TRUSTED_PROXIES`,
IPs o CIDRs IPv4/IPv6 separados por comas; default `127.0.0.0/8, ::1,
10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16` — loopback + rangos privados,
que cubre un proxy en la misma máquina o la red privada del contenedor).
Todo lo demás recibe un `403` seco ("HTTPS required") y NADA se procesa —
una cabecera falsificada desde una IP no confiable recibe el mismo 403.
Un valor que no parsea impide el arranque. Con `false` (default) la
cabecera se ignora por completo.

Proxies que envían la cabecera:

* **nginx** — añade `proxy_set_header X-Forwarded-Proto $scheme;` a tu
  `location` (más el `proxy_pass http://127.0.0.1:8765;` de siempre y un
  `proxy_set_header Host $host;`).
* **Caddy** — envía `X-Forwarded-Proto` automáticamente con `reverse_proxy`.
* **Cloudflare Tunnel / CDN** — la envían solos.

Publica el puerto sólo en la interfaz que alcance tu proxy:
`BOT_EDICION_BIND_IP=127.0.0.1` para un proxy local (default), o la IP de
la interfaz privada para un proxy en red. `BOT_EDICION_BIND_IP` es cosa
del compose — el binario nunca la lee.

### 5. Conecta tu cliente de IA

URL para todos los clientes HTTP: `http://127.0.0.1:8765/mcp` (local) o tu
URL pública HTTPS `https://<tu-dominio>/mcp` detrás del proxy (modo
sólo-HTTPS, paso 4). El puerto es `BOT_EDICION_PORT` (default 8765).
Cabecera: SIEMPRE `Authorization: Bearer <valor>` con tu key
`BOT_EDICION_HTTP_TOKEN` (obligatoria desde 0.4.0). Tras tu proxy el
cliente no necesita nada más — el proxy añade `X-Forwarded-Proto: https`.

**Claude Desktop** — `claude_desktop_config.json` (Ajustes → Developer →
Edit Config), con *MCP HTTP nativo*:

```json
{
  "mcpServers": {
    "bot-edicion": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp",
      "headers": { "Authorization": "Bearer <tu key / your key>" }
    }
  }
}
```

Si tu versión de Claude Desktop no soporta MCP HTTP nativo, usa el puente
`mcp-remote` (necesita Node.js):

```json
{
  "mcpServers": {
    "bot-edicion": {
      "command": "npx",
      "args": [
        "-y", "mcp-remote",
        "http://127.0.0.1:8765/mcp",
        "--header", "Authorization: Bearer <tu key / your key>"
      ]
    }
  }
}
```

**Claude Code** (terminal):

```bash
claude mcp add --transport http bot-edicion http://127.0.0.1:8765/mcp \
  --header "Authorization: Bearer <tu key / your key>"
```

**Cursor** — `~/.cursor/mcp.json` (o el `.cursor/mcp.json` del proyecto):

```json
{
  "mcpServers": {
    "bot-edicion": {
      "url": "http://127.0.0.1:8765/mcp",
      "headers": { "Authorization": "Bearer <tu key / your key>" }
    }
  }
}
```

**VS Code** — `.vscode/mcp.json` (entrada de servidores MCP):

```json
{
  "servers": {
    "bot-edicion": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp",
      "headers": { "Authorization": "Bearer <tu key / your key>" }
    }
  }
}
```

**Cualquier otro cliente (Streamable HTTP genérico):** endpoint
`http://127.0.0.1:8765/mcp`, transporte *Streamable HTTP*, y la cabecera
`Authorization: Bearer` SIEMPRE se exige (key obligatoria — paso 4). Por
ejemplo con el MCP Inspector:

```bash
npx @modelcontextprotocol/inspector \
  --cli http://127.0.0.1:8765/mcp --transport http \
  --header "Authorization: Bearer <tu key / your key>"
```

**Alternativa stdio** — para clientes que sólo hablan MCP stdio, no uses
el servidor HTTP:

```bash
docker compose run --rm -i bot-edicion serve --stdio
```

Apunta el `command` de tu cliente a esto (el protocolo MCP va por
stdin/stdout). Fíjate en la `-i` (stdin interactivo) — sin ella el cliente
no puede hablar con el proceso. Los clientes web también envían cabecera
`Origin`: los orígenes de loopback ya están permitidos; extras se añaden
con `BOT_EDICION_ALLOWED_ORIGINS` en `.env`.

### 6. Primera sesión (inicio rápido)

Pide a tu cliente de IA, en orden — ejercita estado, catálogo y un probe
real. Sustituye los nombres de grupos/canales por los que existan en tu
servidor.

**Prompt en inglés:**

> Call `connection_status` and tell me the server version, the editor's
> database id and its groups. Then call `permissions_search` with text
> "create channel" and show me the exact permission names found. Finally,
> create a test channel named `Test Lobby` under `Lobby` with
> `channel_create`, then verify a guest client cannot delete it:
> `probe_run` with one case named "guest-delete", as_server_groups `[]`,
> actions `[{ "join_channel": { "path": "Lobby/Test Lobby" } },
> { "delete_channel": { "path": "Lobby/Test Lobby" } }]` and expect
> `["allowed", "denied"]`. Explain the rendered table.

**Prompt en español:**

> Llama a `connection_status` y dime la versión del servidor, el id de base
> de datos del editor y sus grupos. Después llama a `permissions_search`
> con texto "create channel" y muéstrame los nombres exactos de permisos
> que encuentre. Por último, crea un canal de prueba llamado
> `Test Lobby` bajo `Lobby` con `channel_create`, y verifica que un
> invitado no pueda borrarlo: `probe_run` con un caso llamado
> "guest-delete", as_server_groups `[]`, acciones
> `[{ "join_channel": { "path": "Lobby/Test Lobby" } },
> { "delete_channel": { "path": "Lobby/Test Lobby" } }]` y expect
> `["allowed", "denied"]`. Explica la tabla `rendered`.

Si `connection_status` muestra `Connecting`/`Reconnecting` en vez de un
estado estable, o una llamada falla con un mensaje de UDP/conexión, mira
[troubleshooting.md](troubleshooting.md).

### 7. Resumen de seguridad

Primero, tres líneas:

1. **La IA no puede desactivar las protecciones.** Los guards G1–G5 están
   compilados y se interponen delante de toda escritura de cualquier camino
   (tools, restores, probes); una llamada bloqueada jamás llega al servidor.
2. **Las operaciones destructivas se ejecutan al instante — pero con
   red de seguridad.** Los borrados, quitas de permisos, restores,
   plantillas y TODA llamada a `server_edit` se ejecutan de inmediato;
   antes de ejecutar se escribe un pre-snapshot automático
   (`auto-<ts>.json`), y `snapshot_restore` es la vuelta atrás
   documentada. Usa el flag opcional `dry_run` para previsualizar sin
   efectos.
3. **Los secretos se quedan locales.** La privilege key se consume una vez
   y nunca se guarda; la identidad admin va cifrada (`age`) en `./data`; el
   log de auditoría redacta los secretos antes de escribirlos.

Las cinco reglas fijas:

| Regla | En una frase |
|---|---|
| **G1** | El canal por defecto y cualquiera de sus ancestros jamás se borran (editarlos/moverlos sí está permitido). |
| **G2** | Los grupos Server Admin otorgados en el enroll (más todo grupo cuyo nombre contenga "admin") no se pueden borrar, renombrar, re-permisionar, copiar, editar miembros, recibir privilege keys ni volverse grupo por defecto — sólo el comando CLI `protect` gestiona esa lista, jamás la IA. |
| **G3** | El bot nunca puede bloquearse a sí mismo: sus permisos de cliente, sus membresías de grupo, sus permisos críticos y el security level de identidad sólo pueden moverse en la dirección segura; fail-closed si el editor no se resuelve. |
| **G4** | Los clientes probe de prueba jamás reciben un grupo protegido y sólo se limpian por su UID generado (nunca por nickname). |
| **G5** | El modo test es opt-in vía entorno (`BOT_EDICION_TEST_MODE=1`, sólo para desarrollo/validación): con él activo, sólo se permite escribir sobre entidades cuyo nombre empieza por `[mcp-test]` — y `server_edit` queda bloqueado por completo. En producción no se activa: no se añade prefijo a ningún nombre. |

El flujo destructivo en un párrafo: una llamada destructiva **se ejecuta
al instante** (no hay paso de confirmación alguno). Antes de
ejecutar se escribe un pre-snapshot automático `auto-<ts>.json` en el
directorio de snapshots del perfil, de modo que `snapshot_restore` siempre
devuelve el servidor a su estado previo. Ocho tools destructivas aceptan
además un flag opcional `dry_run` (por defecto `false`) que previsualiza
los cambios sin ningún efecto. Toda operación queda en el log de
auditoría del perfil.

La documentación de seguridad completa (modelo de amenazas, riesgos
residuales, endurecimiento operativo): disponible del vendedor a petición
(`docs/security.md`).

### 8. Problemas

Puerto ocupado, UDP inalcanzable, errores de clone tras reinicios rápidos,
clave maestra perdida, backups, actualizaciones → mira
[troubleshooting.md](troubleshooting.md). La referencia completa de tools
está en `docs/tools.md` (también disponible del vendedor); tu cliente de IA
recibe el mismo conocimiento en las instructions del servidor al arrancar.
