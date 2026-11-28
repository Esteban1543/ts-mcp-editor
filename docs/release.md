# Release process (seller-facing)

How to cut a release of **Bot Edicion**: bump the version, run the full
quality gates, build the deliverable package, verify it, and hand it off.
Everything runs from the project folder; all dev commands go through the
dev container (`DC="docker compose -f compose.dev.yaml"`), except
`docker build/save` which run on the HOST (D13).

## 0. Preconditions

* Working tree backed up: `DC run --rm dev cargo xtask backup`
  (excludes `target/ .cache/ .data/ .backups/ dist/ .env deploy/.env`
  automatically).
* `.env` present (dev credentials) — never packaged, never committed.
* `find . -user root` → empty. If not, fix ownership before packaging
  (`sudo chown -R $(id -u):$(id -g) .`) so the release artifacts don't
  carry root-owned files.

## 1. Bump the version

Single source of truth: `version` in `[workspace.package]` of the root
`Cargo.toml` (today `1.0.0`). All crates inherit it; `docker/Dockerfile`
receives it as `BOT_EDICION_VERSION`; `cargo xtask dist` reads it and pins
the image tag + package folder name (`dist/bot-edicion-<version>/`).

Conventions:

* **Semver** in `MAJOR.MINOR.PATCH`. For this product: PATCH = fixes,
  MINOR = new tools/behaviors, MAJOR = breaking (new data layout, changed
  tool schemas).
* Record the release under **Changelog** (bottom of this file) BEFORE
  building the package: what changed, known issues, whether data/layout
  migration is needed for the buyer.

## 2. Full quality gates (all must pass, in order)

```bash
DC="docker compose -f compose.dev.yaml"

# (a) static + unit/integration: fmt, check, clippy -D warnings, tests, cargo deny
$DC run --rm dev cargo xtask qa

# (b) live suites against the local TeaSpeak fixture (destructive allowed)
$DC up -d teaspeak
$DC run --rm -e BOT_EDICION_LIVE_PROFILE=local dev cargo xtask live

# (c) state independence: reset the fixture and repeat (b) green
scripts/ts-reset.sh
$DC run --rm -e BOT_EDICION_LIVE_PROFILE=local dev cargo xtask live
```

Notes:

* `cargo xtask qa` runs fmt per package (never `--all`: `vendor/`),
  `cargo check --workspace --all-targets`, clippy `-D warnings`,
  `cargo test --workspace` and `cargo deny check licenses advisories
  bans`.
* **RUSTSEC re-evaluation (every release).** `deny.toml` currently ignores
  `RUSTSEC-2026-0387` (timing side-channel in `crypto-bigint 0.5.5`; no
  patched 0.5.x exists; local-process applicability only: age identity
  decryption + ECDH with the administered server). Run
  `$DC run --rm dev cargo deny check advisories`, read the advisory list
  and re-judge the ignore: if a patched version appeared, upgrade and
  REMOVE the ignore entry; if the reasoning no longer holds, stop and
  reassess before shipping.
* **Optional but recommended for releases with behavior changes: the
  real-server validation (Fase 7).** Against the administered real server
  with the `principal` profile and `BOT_EDICION_TEST_MODE=1`
  (`--features live,real` harness), verify: zero `[mcp-test]` leftovers,
  empty diff of non-test state after cleanup, G1–G3 blocks holding. This
  consumes nothing (no privilege key); probes appear on the server for
  seconds.

## 3. Build the deliverable package

`dist` needs docker, which the dev container does not have: compile the
xtask binary in dev, run it on the HOST (the `target/` folder is shared
through the `.` bind mount):

```bash
# in dev: build the host-side binary
$DC run --rm dev cargo build --release -p xtask

# on the HOST: build image + assemble dist/bot-edicion-<version>/
./target/release/xtask dist
```

What `dist` does (xtask/src/dist.rs):

1. `docker build -f docker/Dockerfile --build-arg
   BOT_EDICION_VERSION=<version> -t bot-edicion:<version> .` (release
   build inside multi-stage; first run takes minutes).
2. Fresh `dist/bot-edicion-<version>/` (previous folder removed).
3. `docker save | gzip -9` → `bot-edicion-<version>-image.tar.gz`.
4. `deploy/compose.yaml` copied with `image: bot-edicion:<version>`
   pinned; `deploy/.env.example` copied.
5. `SHA256SUMS` over the three files.

Acceptance for the image (D17): `linux/amd64`, ~<50 MB, runs as nonroot
(65532), read-only root filesystem except `/data`, `cap_drop: ALL`,
`no-new-privileges`, `init: true`, healthcheck (`bot-edicion health`).

## 4. Verify the package

```bash
cd dist/bot-edicion-<version>
sha256sum -c SHA256SUMS          # all three OK
```

Then smoke it in a clean folder (the 6.1 flow — buyer's first five
minutes):

```bash
mkdir /tmp/bot-smoke && cp dist/bot-edicion-<version>/* /tmp/bot-smoke/ && cd /tmp/bot-smoke
docker load -i bot-edicion-<version>-image.tar.gz
cp .env.example .env             # fill BOT_EDICION_MASTER_KEY (throwaway)
mkdir data && chown 65532:65532 data   # Linux Engine
docker compose up -d
docker compose ps                # → healthy
# default: no auth (loopback-only). Optional: set BOT_EDICION_HTTP_TOKEN
# in .env and send that Bearer from the client.
# optional full test with the local fixture: enroll a throwaway profile
# against teaspeak (published on 127.0.0.1:9987/udp for this) and call
# connection_status through the MCP endpoint. Use a fresh privilege key.
docker compose down -v
```

Clean up the smoke folder (it contains a throwaway token/identity). The
real-server E2E of Fase 7 (`e2e_http` against the release image) is the
deeper check; run it before the smoke if the release changes tools or
serving.

## 5. Package hand-off

`dist/` contains the runtime package. The complete hand-off to a buyer is:

| File | Source |
|---|---|
| `bot-edicion-<version>-image.tar.gz` | `dist/bot-edicion-<version>/` |
| `compose.yaml`, `.env.example`, `SHA256SUMS` | `dist/bot-edicion-<version>/` |
| `README.md` (EN/ES install guide) | `deploy/README.md` |
| `docs/tools.md`, `docs/troubleshooting.md` | `docs/` |
| `docs/security.md` (on request) | `docs/` |

`dist` copies only compose + .env.example + image — the documents must be
attached by the delivery channel (email/ticket/download bundle). Quote the
SHA-256 of the image tar.gz in the hand-off message so the buyer can verify
their download. Never include: `.env`, `data/`, `.data/`, `.backups/`,
dev fixtures, TeaSpeak binaries, or any real credential.

## 6. Post-release

* Close the release entry under Changelog below.
* `DC run --rm dev cargo xtask backup` (final backup; also keep an
  out-of-folder copy — D19's backup does not protect against deleting the
  folder itself).
* `find . -user root` → empty; `git status` is not used in this project
  (no git), the backup archive is the record.

## Changelog

### 1.0.0 — primer release público
* **First public release of the repository (GitHub) / primer release
  público del repo (GitHub).** Functionally IDENTICAL to 0.4.0 (no code,
  tools, guards or behavior changes — same deployed binary): the version
  bump marks the open-source publication. / Funcionalmente IDÉNTICO a
  0.4.0 (sin cambios de código, tools, guards ni comportamiento — el
  mismo binario desplegado): el bump de versión marca la publicación
  como código abierto.
* **Example IP sanitized / IP de ejemplo saneada.** The real administered
  server address that leaked into docs and tests is replaced by the
  documentation range address `203.0.113.10` (port `5050` unchanged) in
  the `server_connect` doc example and unit tests, the offline HTTP test
  and `docs/tools.md` / `docs/phase0-report.md`. / La dirección del
  servidor real administrado que aparecía en docs y tests se sustituye
  por la IP de rango de documentación `203.0.113.10` (el puerto `5050`
  se queda) en el ejemplo doc de `server_connect` y sus tests, el test
  HTTP offline y `docs/tools.md` / `docs/phase0-report.md`.
* **Repository files / ficheros de repo:** root `README.md` (project
  overview, architecture, development, deployment, security), `.gitignore`
  and dual licensing `LICENSE-MIT` + `LICENSE-APACHE` (the workspace
  already declared `MIT OR Apache-2.0`; third-party attribution lives in
  `vendor/NOTICE`). / README raíz, `.gitignore` y licencia dual
  `LICENSE-MIT` + `LICENSE-APACHE` (el workspace ya declaraba
  `MIT OR Apache-2.0`; las atribuciones de terceros viven en
  `vendor/NOTICE`).

### 0.4.0
* **BREAKING: the MCP HTTP endpoint requires a bearer key / CAMBIO
  INCOMPATIBLE: el endpoint HTTP del MCP exige una key Bearer.**
  `BOT_EDICION_HTTP_TOKEN` is now MANDATORY: HTTP `serve` REFUSES to start
  when the env is missing, empty or shorter than 32 characters (bilingual
  error suggests `openssl rand -hex 32`; the value is never printed,
  logged or audited — D7). There is NO way to disable it; stdio is
  unchanged (no port, no key). MIGRATION: generate a key, put it in `.env`
  (`BOT_EDICION_HTTP_TOKEN=<key>`) and configure every MCP client with
  `Authorization: Bearer <key>`. / `BOT_EDICION_HTTP_TOKEN` pasa a ser
  OBLIGATORIA: `serve` por HTTP NO arranca si falta, está vacía o mide
  menos de 32 caracteres (error bilingüe con la pista `openssl rand -hex
  32`; el valor jamás se imprime, loguea ni audita — D7). No hay forma de
  desactivarla; stdio no cambia. MIGRACIÓN: genera una key, ponla en `.env`
  y configura cada cliente MCP con `Authorization: Bearer <key>`.
* **HTTPS-only mode behind your proxy / modo "sólo HTTPS" detrás de tu
  proxy.** `BOT_EDICION_HTTPS_ONLY` (STRICT boolean: only `true`/`false`;
  `1`/`yes`/anything else refuses startup) makes every request require
  `X-Forwarded-Proto: https` FROM a trusted proxy IP
  (`BOT_EDICION_TRUSTED_PROXIES`, comma-separated IPv4/IPv6 IPs/CIDRs;
  default `127.0.0.0/8, ::1, 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16`;
  unparseable values refuse startup). Otherwise: bare 403 "HTTPS required"
  and nothing is processed (the key is not even evaluated). Spoofed
  headers from non-trusted peers get the same 403. The bot does NO TLS —
  your proxy (nginx/Caddy/Cloudflare) terminates it and sends the header.
  With `false` (default) the header is ignored entirely. `health` sends
  the header automatically when the mode is on. / Booleano ESTRICTO;
  exige `X-Forwarded-Proto: https` desde una IP de proxy de confianza
  (default: loopback + rangos privados; CIDR a mano con std::net, sin
  dependencias nuevas); si no, 403 seco y nada se procesa. El bot NO hace
  TLS. Con `false` la cabecera se ignora.
* **MCP port via env / puerto del MCP por env.** `BOT_EDICION_PORT`
  (1..=65535, default 8765; invalid refuses startup). A `--bind` value
  WINS over the env; without `--bind` the server listens on
  `0.0.0.0:$BOT_EDICION_PORT` (the container maps the port; on the HOST
  use `--bind 127.0.0.1:<port>` for loopback). `health` points to
  `127.0.0.1:$BOT_EDICION_PORT` when `--url` is omitted.
  `BOT_EDICION_BIND_IP` is compose-only (host publication interface) —
  the binary never reads it. / Puerto por env; un `--bind` explícito
  gana; sin `--bind` escucha en `0.0.0.0:$PORT`. `health` apunta al
  puerto de la env. `BOT_EDICION_BIND_IP` es SOLO del compose.
* **Deployment package / paquete de entrega:** `deploy/compose.yaml` now
  has `env_file: required: true` (the service refuses to start without
  `.env`), publishes `"${BOT_EDICION_BIND_IP:-127.0.0.1}:${BOT_EDICION_PORT:-8765}:${BOT_EDICION_PORT:-8765}"`,
  and runs plain `serve` (the binary resolves `0.0.0.0:$PORT` itself).
  New `deploy/.env` (production, 0600, own key, HTTPS-only on) and
  `deploy/.env.example` (bilingual template); `cargo xtask backup` excludes
  `deploy/.env`. / compose con `.env` obligatorio y puertos por env;
  nuevo `deploy/.env` (producción, 0600) excluido de backups.

### 0.3.1
* **server_connect detects a LOST admin rank on a KNOWN server and
  re-enrolls with a new privilege key / `server_connect` detecta la
  pérdida de rango en un servidor conocido y re-enrola con una key
  nueva.** After a server reset/restart the bot re-connects as guest with
  its saved identity and every tool fails on permissions (the 0.3.0 design
  assumed a known server always keeps its access — false). Now, on BOTH
  connected paths (fresh connect and already-connected), the tool compares
  the profile's persisted protected groups against the bot's LIVE groups:
  if the profile enrolled with protected groups and the bot has NONE of
  them, a NEW single-use privilege key re-enrolls the EXISTING profile
  with the SAME identity (the key is consumed, groups restored, note
  "access lost after server reset → privilege key used to re-enroll (same
  identity)"); WITHOUT a key it connects as guest (not an error) and the
  note tells the AI to ask the user for a new single-use key and call
  server_connect again. A THIRD form is covered the same way: when the
  guarded connect cannot even be PREPARED (the real reset symptom: a
  guest without `servergrouplist` fails the G2 union with error 2568) it
  is treated as loss too — with a key it re-enrolls the same way (the
  enroll core works at guest level), without a key the error carries the
  same guidance. The key is never echoed anywhere (D7). / Tras un
  reset del servidor el bot re-entra como guest con su identidad guardada
  y todas las tools fallan por permisos. Ahora la tool compara los grupos
  protegidos persistidos del perfil con los grupos VIVOS del bot en los
  dos caminos con conexión: si el perfil enroló con grupos protegidos y el
  bot no tiene NINGUNO, una privilege key NUEVA re-enrola el perfil
  EXISTENTE con la MISMA identidad (la key se consume, los grupos se
  restauran, nota "acceso perdido tras reset del servidor → privilege key
  usada para re-enrolar (misma identidad)"); SIN key conecta como guest
  (no es error) y la nota pide una key nueva de un solo uso y repetir
  server_connect. Una TERCERA forma se cubre igual: cuando la conexión con
  guard NI SIQUIERA se puede preparar (el síntoma real del reset: un guest
  sin `servergrouplist` falla la unión G2 con error 2568) se trata como
  pérdida también — con key re-enrola igual (el core de enrol trabaja a
  nivel guest), sin key el error lleva la misma guía. La key jamás aparece
  en ningún punto (D7).

### 0.3.0 — 2026-11-26
* **No `.env` needed anymore / ya no hace falta `.env`.** `serve` reads
  the age master key from `BOT_EDICION_MASTER_KEY` or, when unset, from
  `<data>/master.key` (auto-generated on first start, mode 0600; the env
  wins when both exist). Migration: keep your `.env` AS IS, or copy its
  `BOT_EDICION_MASTER_KEY` value into `<data>/master.key` — with NEITHER,
  an already-enrolled identity cannot be decrypted and the error message
  explains exactly that (set the env or restore the original master.key;
  deleting the file generates a NEW key that cannot read old identities).
  / El `serve` lee la clave maestra de la env o de `<data>/master.key`
  (auto-generada); migración: conserva el `.env` o copia su valor a
  `<data>/master.key`.
* **New connection tools / nuevas tools de conexión (40 tools total).**
  `server_connect {host, port?, privilege_key?, name?, nickname_prefix?,
  client_mode?}` connects or SWITCHES the administered server from the AI
  itself: a known server (same host:port) reuses its enrolled identity and
  ignores the key; a NEW server requires a single-use privilege key
  (consumed on enroll, never stored/logged/returned).
  `server_disconnect` makes the bot leave the TS3 server. / El MCP elige y
  cambia de servidor con tools; la key sólo para servidores nuevos.
* **Serve may start with NO profile / arranque sin perfil.** With 0 or
  several profiles and no `--profile`, `serve` starts anyway and the AI
  picks the server with `server_connect` (any tool without a connection
  gets a bilingual hint naming it). / La IA elige servidor con
  `server_connect`.
* **Idle disconnect + auto-reconnect / desconexión por inactividad y
  reconexión automática.** After `BOT_EDICION_IDLE_SECS` (default 60;
  `0` = disabled) without tool activity the bot leaves the server by
  itself; after ANY disconnect the next tool reconnects automatically
  (reconnects counted in `connect_count`; `connection_status`/
  `profile_list` only PEEK, they never force a connection). / Tras el idle
  el bot se sale solo; cualquier tool reconecta.
* **Deployment package / paquete de entrega:** `deploy/compose.yaml` makes
  `env_file` OPTIONAL (`required: false`); `deploy/README.md` startup
  steps updated (step 2 fill-in optional; `server_connect` from the MCP
  can replace the CLI `enroll` for the first server). / `.env` opcional en
  el compose y pasos de arranque actualizados.

### 0.2.1
* MCP `inputSchema`s are now FLAT: no `$ref`/`$defs`/`type:[T,"null"]` —
  clients that flattened schemas to `{}` see every argument. / Esquemas
  MCP planos y autoexplicativos.
* Flat permission target for `perm_set` / `perm_remove` / `perm_list`
  (`{"target_type": "server_group", "group": "VIP", "perms": […]}`);
  legacy nested shape (object or JSON string) still accepted. / Target de
  permisos plano, con la forma legada anidada por compatibilidad.
* Tolerant values: `"1"`, `1`, `"true"`, `true` all work for numbers and
  booleans. / Valores tolerantes.
* The 12 tools with non-trivial arguments carry an
  `Ejemplo / Example: {json}` line in their descriptions. / Ejemplos en
  descripciones.
* Server INSTRUCTIONS gained a 5-step flow guide with examples. / Guía de
  flujo en las INSTRUCTIONS.

### 0.1.0 — first release
* MCP server (Streamable HTTP on `127.0.0.1:8765/mcp`, Bearer, or
  `--stdio`) with 39 tools (read 9, changes 17, catalog 4, security 7,
  probes 2) + 2 catalog resources; guards G1–G5; confirmation-token flow
  for destructive ops; snapshots/diff/restore; embedded templates
  (gamer/clan/social); audit log; probe clients; CLI `enroll`, `profile`,
  `identity export`, `protect`, `serve`, `token`, `health`.
* Known limitation: `RUSTSEC-2026-0387` ignored (see §2); single-arch
  `linux/amd64`; channel names containing `/` not addressable by path.
