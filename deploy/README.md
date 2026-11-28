# Bot Edicion — guía de producción (Docker Compose) / production guide

Bot Edicion corre en tu propia máquina (Docker), se conecta a un servidor
TeaSpeak **como cliente normal por UDP** — sin ServerQuery — y expone un
endpoint MCP (Streamable HTTP) en `http://127.0.0.1:8765/mcp`, SIEMPRE
protegido con una key `Authorization: Bearer` obligatoria.

Bot Edicion runs on your own machine (Docker), connects to a TeaSpeak
server **as a regular client over UDP** — no ServerQuery — and exposes an
MCP endpoint (Streamable HTTP) at `http://127.0.0.1:8765/mcp`, ALWAYS
protected by a mandatory `Authorization: Bearer` key.

*Este documento es bilingüe: español primero, espejo completo en inglés
debajo.*
*This document is bilingual: Spanish first, full English mirror below.*

---

## Español

### 1. Primera vez

El compose vive en la **raíz del repo** (`compose.yaml`); el `.env` de
producción es `deploy/.env`:

```bash
cp deploy/.env.example deploy/.env
chmod 600 deploy/.env
openssl rand -hex 32        # pega el resultado en BOT_EDICION_HTTP_TOKEN
```

La key Bearer es OBLIGATORIA (≥ 32 caracteres): sin ella el servicio **se
niega a arrancar**. Guarda una copia de la key FUERA de esta máquina.

El directorio de estado `.data/bot-edicion` ya existe en esta instalación
(dueño uid 1000). En una instalación limpia (clone sin él) créalo con el
uid dueño del repo:

```bash
mkdir -p .data/bot-edicion && chown 1000:1000 .data/bot-edicion
```

Primer arranque, desde la raíz (el primer `up` compila la imagen; tarda):

```bash
docker compose up --build -d
docker compose ps           # STATUS debe acabar en "(healthy)"
```

El enroll del primer servidor se hace DESDE TU CLIENTE MCP con la tool
`server_connect` (`privilege_key` para un servidor NUEVO; se consume una
vez y jamás se guarda) — ver el `README.md` raíz.

### 2. Arrancar / actualizar

* Arrancar o actualizar, siempre desde la raíz:
  `docker compose up --build -d` (el alias `doco-up` del dueño es
  exactamente eso más `docker compose logs -f`).
* Actualizar: `git pull && docker compose up --build -d`.
* NO hay registry: la imagen se construye localmente desde tu checkout, así
  que `docker compose pull` **no aplica**.

### 3. Operar (equivalentes a los aliases doco-* del dueño)

| Alias | Equivalente |
|---|---|
| `doco-logs` | `docker compose logs -f --tail 100` |
| `doco-restart` | `docker compose restart` |
| `doco-down` | `docker compose down --remove-orphans` |
| `doco-ps` | `docker compose ps` |

`down`/`restart` sólo afectan al proyecto de producción (`name:
bot-edicion` en `compose.yaml`); el compose de desarrollo es OTRO proyecto
de Compose, así que sus contenedores nunca se tocan.

### 4. Volver atrás

```bash
git checkout <tag> && docker compose up --build -d   # tags posteriores al compose raíz
```

El estado de `.data/bot-edicion` persiste entre versiones.

Excepción `v1.0.0`: ese tag es ANTERIOR al compose raíz (no trae
`compose.yaml`), así que el rollback de arriba NO le aplica. Para volver
a `v1.0.0`, restaura el contenedor manual con la imagen
`bot-edicion:1.0.0` (sigue cargada en local); el comando exacto está en
[docs/troubleshooting.md](../docs/troubleshooting.md).

### 5. Proxy y HTTPS

* Con `BOT_EDICION_HTTPS_ONLY=true` (en `deploy/.env`) toda petición debe
  llegar con `X-Forwarded-Proto: https` DESDE una IP de
  `BOT_EDICION_TRUSTED_PROXIES`; tu proxy reverse termina el TLS (el bot
  NUNCA hace TLS).
* Mientras llames al bot directo por loopback en modo sólo-HTTPS, tu
  cliente MCP envía la cabecera manual `X-Forwarded-Proto: https`; cuando
  haya un proxy público delante, QUITA esa cabecera manual del cliente —
  la pone el proxy (nginx: `proxy_set_header X-Forwarded-Proto $scheme;`;
  Caddy y Cloudflare la envían solos) y lista su IP en
  `BOT_EDICION_TRUSTED_PROXIES`.

### 6. Seguridad

* La key Bearer es obligatoria (≥ 32 chars) y vive SÓLO en `deploy/.env`
  (`chmod 600`; jamás se commitea — ver `.gitignore`).
* El puerto sólo se publica en `127.0.0.1` del host (mapeo fijo
  `127.0.0.1:8765:8765`); para exponerlo al exterior, reverse proxy en la
  misma máquina + `BOT_EDICION_TRUSTED_PROXIES`.
* El volumen `.data/bot-edicion` contiene la identidad admin cifrada:
  perder la master key = perder el rango de Server Admin (la única
  recuperación es re-enrolar con una privilege key nueva). Copia de
  seguridad de ese directorio + copia de la key guardada FUERA de la
  máquina.
* `cargo xtask backup` excluye los secretos (`.env`, `deploy/.env`, keys).

Problemas comunes: [docs/troubleshooting.md](../docs/troubleshooting.md).

---

## English

### 1. First time

The compose file lives at the **repo root** (`compose.yaml`); the
production `.env` is `deploy/.env`:

```bash
cp deploy/.env.example deploy/.env
chmod 600 deploy/.env
openssl rand -hex 32        # paste the result into BOT_EDICION_HTTP_TOKEN
```

The bearer key is MANDATORY (≥ 32 chars): without it the service **refuses
to start**. Keep a copy of the key OUTSIDE this machine.

The state directory `.data/bot-edicion` already exists in this
installation (owner uid 1000). On a clean install (a clone without it),
create it with the uid that owns the repo:

```bash
mkdir -p .data/bot-edicion && chown 1000:1000 .data/bot-edicion
```

First start, from the root (the first `up` builds the image; it takes a
while):

```bash
docker compose up --build -d
docker compose ps           # STATUS should end in "(healthy)"
```

Enroll the first server FROM YOUR MCP CLIENT with the `server_connect`
tool (`privilege_key` for a NEW server; consumed once, never stored) —
see the root `README.md`.

### 2. Start / update

* Start or update, always from the root:
  `docker compose up --build -d` (the owner's `doco-up` alias is exactly
  that plus `docker compose logs -f`).
* Update: `git pull && docker compose up --build -d`.
* There is NO registry: the image is built locally from your checkout, so
  `docker compose pull` does NOT apply.

### 3. Operate (equivalents of the owner's doco-* aliases)

| Alias | Equivalent |
|---|---|
| `doco-logs` | `docker compose logs -f --tail 100` |
| `doco-restart` | `docker compose restart` |
| `doco-down` | `docker compose down --remove-orphans` |
| `doco-ps` | `docker compose ps` |

`down`/`restart` only affect the production project (`name: bot-edicion`
in `compose.yaml`); the development compose is a SEPARATE Compose
project, so its containers are never touched.

### 4. Roll back

```bash
git checkout <tag> && docker compose up --build -d   # tags from the root compose onward
```

State in `.data/bot-edicion` persists across versions.

Exception `v1.0.0`: that tag PREDATES the root compose (it ships no
`compose.yaml`), so the rollback above does NOT apply to it. To go back
to `v1.0.0`, restore the manual container with the image
`bot-edicion:1.0.0` (still loaded locally); the exact command is in
[docs/troubleshooting.md](../docs/troubleshooting.md).

### 5. Proxy and HTTPS

* With `BOT_EDICION_HTTPS_ONLY=true` (in `deploy/.env`) every request must
  arrive with `X-Forwarded-Proto: https` FROM an IP listed in
  `BOT_EDICION_TRUSTED_PROXIES`; your reverse proxy terminates the TLS
  (the bot NEVER does TLS).
* While you call the bot directly on loopback in HTTPS-only mode, your
  MCP client sends the manual `X-Forwarded-Proto: https` header; once a
  public proxy is in front, REMOVE that manual header from the client —
  the proxy sets it (nginx: `proxy_set_header X-Forwarded-Proto
  $scheme;`; Caddy and Cloudflare send it automatically) and list its IP
  in `BOT_EDICION_TRUSTED_PROXIES`.

### 6. Security

* The bearer key is mandatory (≥ 32 chars) and lives ONLY in
  `deploy/.env` (`chmod 600`; never committed — see `.gitignore`).
* The port is published ONLY on the host's `127.0.0.1` (fixed mapping
  `127.0.0.1:8765:8765`); to expose it, a reverse proxy on the same
  machine + `BOT_EDICION_TRUSTED_PROXIES`.
* The `.data/bot-edicion` volume holds the encrypted admin identity:
  losing the master key loses the Server Admin rank (the only recovery is
  re-enrolling with a new privilege key). Back up that directory plus a
  copy of the key kept OUTSIDE the machine.
* `cargo xtask backup` excludes secrets (`.env`, `deploy/.env`, keys).

Common problems: [docs/troubleshooting.md](../docs/troubleshooting.md).
