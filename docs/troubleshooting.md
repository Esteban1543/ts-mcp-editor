# Troubleshooting / Solución de problemas

Common problems with the Bot Edicion deployment and their fixes. Problems
ordered by when they appear: install → enroll → daily use → operations.

Problemas comunes del despliegue de Bot Edicion y sus soluciones, ordenados
por el momento en que aparecen: instalación → enroll → uso diario →
operaciones.

---

## English

### 1. Port 8765 already occupied

**Symptom:** `docker compose up` fails with a bind error, or the health
check stays unhealthy and logs show "address already in use".

**Fix:** something else on your machine already listens on port 8765 (or
whatever `BOT_EDICION_PORT` is in your `.env`). Either stop it, or change
`PORT` in the `.env` (the compose publishes `"${PORT}:${PORT}"`):

```yaml
# .env
PORT=8766
```

Then use `http://127.0.0.1:8766/mcp` in your MCP client. Find the
offender: `docker compose ps`, `docker ps`, or
`ss -tlnp | grep 8765` (Linux) / `lsof -i :8765`.

### 2. UDP blocked or unreachable

**Symptom:** `enroll` fails during the first connection, or tools fail and
`connection_status` shows `Connecting`/`Reconnecting` (the actor retries
with backoff).

**Fix checklist:**

* Is the host and UDP port correct? `enroll --host <ip> --port <udp-port>`;
  the port is UDP (default `9987`) — a TCP port will never work.
* Can this machine even reach it? `docker compose run --rm bot-edicion
  profile test <profile>` re-connects with the enrolled identity.
* Router/firewall in front of the TeaSpeak server must pass UDP to that
  port. A TCP-only port-forward, or a firewall that drops UDP, produces
  exactly this symptom.
* If the server is behind the same host as Docker: a `127.0.0.1` host
  address inside the container refers to the container, not the host. Use
  the LAN address of the server, or on Docker Desktop the special name
  `host.docker.internal` (this is a *Docker Desktop* convenience; see §7).
* The bot joins with a fixed identity and nickname `Bot Edicion (EDITOR)`:
  if it is stuck reconnecting while a clone still holds the slot, see §3.

### 3. Clone / join-rate errors after rapid restarts (521 / 530)

**Symptom:** after restarting the container (or re-running `enroll`) within
a few seconds, the connection is refused with an error like
`too many clones already connected (ip)` (error **521**) or a join-rate
error (**530**). TeaSpeak keeps the old client registered for a short
while, so the fresh connection looks like a clone.

**Fix:** wait about **30 seconds** and try again — the server drops the
stale registration and the same identity joins normally. Nothing is broken
and nothing was lost; the bot's identity is the same one enrolled
previously. Avoid `docker compose restart` in a loop.

### 4. Master key lost

**Symptom:** after changing `BOT_EDICION_MASTER_KEY` in `.env` (or losing
it), every start fails decrypting the identity — the bot cannot recover its
Server Admin identity.

**Fix:** there is no decryption without the original passphrase. Re-enroll
with a NEW privilege key:

1. From your TeaSpeak/TS3 client, create a fresh Server Admin privilege
   key.
2. `docker compose run --rm -it bot-edicion enroll --profile principal
   --host <ip> --port <udp-port>` and paste the new key (or set
   `BOT_EDICION_PRIVILEGE_KEY` in `.env` temporarily and remove it after).
3. Restore the original master key value in `.env` only if you found it —
   otherwise keep the one you just generated.

Snapshots and audit logs of the old profile stay on disk and can still be
read (they are not encrypted with the master key); the old encrypted
identity file becomes unusable. Prevention: keep a copy of
`BOT_EDICION_MASTER_KEY` OUTSIDE the machine from day one.

### 5. Authentication and HTTPS problems (401 / 403)

Since 0.4.0 the MCP HTTP endpoint ALWAYS requires the bearer key:
`BOT_EDICION_HTTP_TOKEN` in `.env` is mandatory (at least 32 characters;
`serve` refuses to start without it). Every client must send exactly
`Authorization: Bearer <value>`; a wrong or missing header gets a bare
`401` (with no details about the transport).

**Symptom 1:** the client connects but every request gets a bare `401`.

**Fix:** check the client sends the header with the SAME value as the env
(`openssl rand -hex 32` generated it; it lives in `.env`, value never
printed anywhere). A stale `Authorization` header from an earlier setup
must be removed or updated. Changing the value in `.env` +
`docker compose restart` rotates it deliberately (update every client
afterwards).

**Symptom 2 (HTTPS-only mode):** every request gets a bare `403` whose
body reads "HTTPS required / se requiere HTTPS" — the key is not even
evaluated.

**Fix:** `BOT_EDICION_HTTPS_ONLY=true` makes the server demand that each
request arrives with `X-Forwarded-Proto: https` FROM a trusted proxy IP
(`BOT_EDICION_TRUSTED_PROXIES`; default loopback + private ranges). So
either call the bot through your reverse proxy (nginx:
`proxy_set_header X-Forwarded-Proto $scheme;` — Caddy and Cloudflare send
it automatically), or set `BOT_EDICION_HTTPS_ONLY=false` if you really
mean to talk to it directly over plain HTTP on loopback. A request that
spoofs the header from a non-trusted IP gets the same 403.

**Symptom 3:** the container restarts forever / `docker compose logs` shows
the bot refusing to start. Since 0.4.0 `serve` (HTTP) refuses to start
when: `BOT_EDICION_HTTP_TOKEN` is missing/empty/shorter than 32 chars;
`BOT_EDICION_HTTPS_ONLY` has any value other than `true`/`false`
(`1`, `yes`, typos → refuse); `BOT_EDICION_PORT` is not a number in
1..=65535; or `BOT_EDICION_TRUSTED_PROXIES` contains an entry that is not
a valid IP/CIDR. The error message (bilingual) names the offending env and
suggests `openssl rand -hex 32` for the key.

**Fix:** correct that variable in the root `.env` and `docker compose up -d` again.
stdio (`serve --stdio`) is unaffected by all of these: it opens no port
and does not require the key.

### 6. Docker fixture-less install: healthy but `connection_status` fails

**Symptom:** `docker compose ps` says `(healthy)`, but every tool call
fails with a connect/UDP error.

**Fix:** this is expected — `health` only proves the MCP process answers
HTTP with a valid JSON-RPC result (200); it does NOT talk UDP to your
TeaSpeak server. The deployment
never includes a TeaSpeak fixture. Check the profile's server
address/port:

* `docker compose run --rm bot-edicion profile list` — shows
  `host:port` per profile.
* `docker compose run --rm bot-edicion profile test <name>` — tries a
  real connection.
* Wrong address → re-enroll or fix `data/profiles.toml` (host/port) and
  `docker compose restart` (profiles load at start).

### 7. Docker Desktop vs Docker Engine

* The deployment needs **no** `host.docker.internal`: the MCP client runs
  on the same machine and reaches the bot via `127.0.0.1:8765`, and the
  TeaSpeak server is reached by its real address.
* `host.docker.internal` matters ONLY in a developer fixture setup where
  the TeaSpeak server runs in a container on the same Docker daemon — the
  buyer never needs it.
* Linux (Engine): remember `mkdir -p .data/bot-edicion && chown 1000:1000 .data/bot-edicion` before
  the first `up` (the container writes as uid 1000). Docker Desktop
  creates the folder with your user automatically.
* `restart: unless-stopped` survives host reboots in both setups; a
  manual `docker compose stop` is respected until you `up` again.

### 8. What lives in the data directory (backup / never share)

Everything persistent lives in `./.data/bot-edicion`:

| Path | What | Back up? | Share? |
|---|---|---|---|
| `data/profiles.toml` | Profile definitions (host, port, mode, nickname prefix, protected groups list). | ✅ yes | ⚠️ it reveals your server address — better not |
| `data/profiles/<name>/identity.age` | The admin identity, encrypted with `age` (0600). | ✅ YES (plus the master key, stored elsewhere) | ❌ NEVER |
| `data/profiles/<name>/snapshots/` | Manual + automatic pre-snapshots (JSON; passwords stored as `password_set: true`). | ✅ yes | ⚠️ shows your server structure |
| `data/profiles/<name>/audit.jsonl` | Operation audit trail (secrets redacted). | ✅ yes | ⚠️ ok if needed |
| `data/profiles/<name>/probes_state.json` | Probe registry for orphan sweeps. | optional | ❌ no |
| (no token file is written — the bearer key lives ONLY in `BOT_EDICION_HTTP_TOKEN`, mandatory since 0.4.0) | — | — |

Also never share `BOT_EDICION_MASTER_KEY` (`.env`) — without it
`identity.age` is worthless, with it the identity is stolen. `data/` is the
whole state: backing up that folder (plus a copy of the master key kept
elsewhere) lets you restore the deployment on a new machine.

### 9. Upgrades

Data persists in `.data/bot-edicion` across upgrades:

1. `git pull`
2. `docker compose up --build -d` from the repo root (rebuilds the image
   and recreates the container; the data volume untouched).
3. `docker compose ps` — wait for `(healthy)`.

Nothing else — there is no registry, so `docker compose pull` does not
apply. Rollback = `git checkout <tag>` (a tag from the root compose
onward) from the root and `docker compose up --build -d` again. If a new
version changes behavior, re-read the changelog shipped with it; your
profiles, identity, snapshots and audit history are kept as-is.

**Exception — `v1.0.0`:** that tag predates the root compose (it ships no
`compose.yaml`), so the rollback above does not work for it. From the
project root, restore the manual container with the locally loaded image
`bot-edicion:1.0.0`:

```bash
docker rm -f bot-edicion
docker run -d --name bot-edicion --restart unless-stopped \
  --env-file .env -p 8765:8765 \
  -v ./.data/bot-edicion:/data -u 1000:1000 bot-edicion:1.0.0 serve
```

### 10. Wrong `Authorization` header in the client

**Symptom:** the client connects but every request gets a bare `401` (no
HTML, no JSON body details).

**Fix:** the client is sending a stale header. Remove it from the client
config — since 0.4.0 the header is ALWAYS required and must be exactly
`Authorization: Bearer <value>` with the same value as
`BOT_EDICION_HTTP_TOKEN` in `.env`. Restart the client after the change.

### 11. Permission denied: which permission governs

**Symptom:** a tool (or a `probe_run` row) fails with `2568 insufficient
client permissions failed_permid=<id>` and you want to know WHICH
permission tipped it over.

**Fix:** the `failed_permid` names the EXACT permission that was missing
(`permission_get` resolves the id to its name); it NEVER carries the
grant bit `0x8000`. Command → gate (evidence: `spikes/phase1-grant`,
TeaSpeak 1.5.6):

| Command | What `failed_permid` names |
|---|---|
| `servergroupaddclient` / `servergroupdelclient` | the client gate 202 `i_client_needed_permission_modify_power`, or 177 `i_server_group_member_add_power` (adding YOURSELF: 178 `i_server_group_self_add_power`) |
| `setclientchannelgroup` | 185 `i_channel_group_member_add_power` |
| `clientaddperm` (`SetClientPermission`) | the client gate 202, or 197 `i_permission_modify_power` |
| `servergroupaddperm` / any write to a GROUP | 175 `i_server_group_modify_power` (gate), then 197 `i_permission_modify_power` (value ceiling) |

Two ceilings to remember:

* **The bot's own value ceiling:** the admin bot cannot write VALUES
  above its `i_permission_modify_power` (197) — in the dev fixture, 75.
  To allow higher values, raise that permission (and its grant) from a
  client with more power; the denial comes back as `2568` naming 197.
* **Grants are read-only:** the grant half of every permission
  (`id|0x8000`) can be SEEN (`permoverview`; `perm_explain` reports it
  as the "grant/needed: no decide" row) but never written or deleted
  over the client protocol on TeaSpeak 1.5.6.

Probe-specific symptoms:

* A case with `target` requires `probe_concurrency >= 2` in the profile
  (actor and target are two simultaneous connections); with a lower
  limit the case fails as a single `(setup)` row before anyone connects.
* Zombie group memberships after a crash (they block `servergroupdel`
  with 4867 "the target group isn't empty"): `probe_cleanup` / the orphan
  sweep removes them BEFORE the `clientdbdelete`.

---

## Español

### 1. Puerto 8765 ya ocupado

**Síntoma:** `docker compose up` falla con error de bind, o el healthcheck
queda unhealthy y los logs muestran "address already in use".

**Solución:** otra cosa de tu máquina ya escucha en el puerto 8765 (o el
que ponga `BOT_EDICION_PORT` en tu `.env`). O la paras, o cambias `PORT`
en el `.env` (el compose publica `"${PORT}:${PORT}"`):

```yaml
# .env
PORT=8766
```

Y usas `http://127.0.0.1:8766/mcp` en tu cliente MCP. Encuentra al
culpable: `docker compose ps`, `docker ps`, o `ss -tlnp | grep 8765`
(Linux) / `lsof -i :8765`.

### 2. UDP bloqueado o inalcanzable

**Síntoma:** `enroll` falla en la primera conexión, o las tools fallan y
`connection_status` muestra `Connecting`/`Reconnecting` (el actor reintenta
con backoff).

**Lista de comprobación:**

* ¿Host y puerto UDP correctos? `enroll --host <ip> --port <puerto-udp>`;
  el puerto es UDP (normalmente `9987`) — un puerto TCP nunca funcionará.
* ¿Llega esta máquina? `docker compose run --rm bot-edicion profile test
  <perfil>` reconecta con la identidad enrolada.
* El router/firewall delante del servidor TeaSpeak debe pasar UDP hacia
  ese puerto. Un port-forward sólo TCP o un firewall que suelta UDP produce
  exactamente este síntoma.
* Si el servidor está en el mismo host que Docker: una dirección
  `127.0.0.1` desde dentro del contenedor apunta al contenedor, no al
  host. Usa la dirección LAN del servidor, o en Docker Desktop el nombre
  especial `host.docker.internal` (es una comodidad de *Docker Desktop*;
  ver §7).
* El bot entra con identidad fija y nickname `Bot Edicion (EDITOR)`: si
  queda atascado reconectando mientras un clone ocupa el hueco, ver §3.

### 3. Errores de clone / join-rate tras reinicios rápidos (521 / 530)

**Síntoma:** tras reiniciar el contenedor (o re-lanzar `enroll`) en pocos
segundos, la conexión se rechaza con un error tipo
`too many clones already connected (ip)` (error **521**) o un error de
join-rate (**530**). TeaSpeak mantiene registrado al cliente viejo un
ratito, así que la conexión nueva parece un clone.

**Solución:** espera unos **30 segundos** y reintenta — el servidor suelta
el registro obsoleto y la misma identidad entra con normalidad. Nada está
roto y nada se perdió; la identidad del bot es la misma enrolada antes.
Evita encadenar `docker compose restart`.

### 4. Clave maestra perdida

**Síntoma:** tras cambiar `BOT_EDICION_MASTER_KEY` en `.env` (o perderla),
cada arranque falla al descifrar la identidad — el bot no puede recuperar
su identidad de Server Admin.

**Solución:** sin la passphrase original no hay descifrado. Re-enrola con
una privilege key NUEVA:

1. Desde tu cliente TeaSpeak/TS3, genera una privilege key de Server Admin
   nueva.
2. `docker compose run --rm -it bot-edicion enroll --profile principal
   --host <ip> --port <puerto-udp>` y pega la key nueva (o fija
   `BOT_EDICION_PRIVILEGE_KEY` en `.env` temporalmente y bórrala después).
3. Devuelve a `.env` la clave maestra original sólo si la encontraste —
   si no, deja la que acabas de generar.

Los snapshots y la auditoría del perfil siguen en disco y se siguen leyendo
(no van cifrados con la clave maestra); el fichero de identidad cifrado
antiguo queda inservible. Prevención: guarda una copia de
`BOT_EDICION_MASTER_KEY` FUERA de la máquina desde el primer día.

### 5. Problemas de autenticación y HTTPS (401 / 403)

Desde 0.4.0 el endpoint HTTP del MCP SIEMPRE exige la key Bearer:
`BOT_EDICION_HTTP_TOKEN` en `.env` es obligatoria (al menos 32 caracteres;
`serve` no arranca sin ella). Todo cliente debe enviar exactamente
`Authorization: Bearer <valor>`; una cabecera ausente o errónea recibe un
`401` seco (sin detalles del transporte).

**Síntoma 1:** el cliente conecta pero cada petición recibe un `401` seco.

**Solución:** comprueba que el cliente envía la cabecera con el MISMO
valor de la env (se generó con `openssl rand -hex 32`; vive en el `.env` de
la raíz, su valor no se imprime en ningún sitio). Una cabecera
`Authorization` vieja de una configuración anterior hay que quitarla o
actualizarla. Cambiar el valor en `.env` + `docker compose restart` lo rota
con criterio (actualiza
después todos los clientes).

**Síntoma 2 (modo sólo-HTTPS):** cada petición recibe un `403` seco cuyo
cuerpo dice "HTTPS required / se requiere HTTPS" — la key ni se evalúa.

**Solución:** con `BOT_EDICION_HTTPS_ONLY=true` el servidor exige que cada
petición llegue con `X-Forwarded-Proto: https` DESDE una IP de proxy de
confianza (`BOT_EDICION_TRUSTED_PROXIES`; default loopback + rangos
privados). O llamas al bot a través de tu proxy reverse (nginx:
`proxy_set_header X-Forwarded-Proto $scheme;` — Caddy y Cloudflare la
envían solos), o pones `BOT_EDICION_HTTPS_ONLY=false` si de verdad quieres
hablarle en directo por HTTP claro en loopback. Una petición que falsifica
la cabecera desde una IP no confiable recibe el mismo 403.

**Síntoma 3:** el contenedor reinicia sin parar / `docker compose logs`
muestra al bot negándose a arrancar. Desde 0.4.0 `serve` (HTTP) no arranca
cuando: `BOT_EDICION_HTTP_TOKEN` falta/está vacía/mide menos de 32 chars;
`BOT_EDICION_HTTPS_ONLY` tiene cualquier valor distinto de `true`/`false`
(`1`, `yes`, typos → rechazo); `BOT_EDICION_PORT` no es un número en
1..=65535; o `BOT_EDICION_TRUSTED_PROXIES` trae una entrada que no es una
IP/CIDR válida. El error (bilingüe) nombra la env culpable y sugiere
`openssl rand -hex 32` para la key.

**Solución:** corrige esa variable en `.env` y vuelve a
`docker compose up -d`. stdio (`serve --stdio`) no le afecta nada de esto:
no abre puerto y no exige key.

### 6. Instalación sin fixture: healthy pero `connection_status` falla

**Síntoma:** `docker compose ps` dice `(healthy)`, pero toda llamada a
tools falla con error de conexión/UDP.

**Solución:** es lo esperado — `health` sólo prueba que el proceso MCP
responde HTTP con un resultado JSON-RPC válido (200); NO habla UDP con tu
servidor TeaSpeak. El
despliegue jamás incluye un fixture TeaSpeak. Comprueba la dirección/
puerto del perfil:

* `docker compose run --rm bot-edicion profile list` — muestra
  `host:puerto` por perfil.
* `docker compose run --rm bot-edicion profile test <nombre>` — intenta
  una conexión real.
* Dirección equivocada → re-enrola o corrige `data/profiles.toml`
  (host/puerto) y `docker compose restart` (los perfiles se cargan al
  arrancar).

### 7. Docker Desktop vs Docker Engine

* El despliegue NO necesita `host.docker.internal`: el cliente MCP corre
  en la misma máquina y llega al bot por `127.0.0.1:8765`, y el servidor
  TeaSpeak se alcanza por su dirección real.
* `host.docker.internal` sólo importa en un entorno de desarrollo donde el
  servidor TeaSpeak corre en un contenedor del mismo daemon Docker — el
  comprador nunca lo necesita.
* Linux (Engine): recuerda `mkdir -p .data/bot-edicion && chown 1000:1000 .data/bot-edicion` antes
  del primer `up` (el contenedor escribe como uid 1000). Docker Desktop
  crea la carpeta con tu usuario automáticamente.
* `restart: unless-stopped` sobrevive a reinicios del host en ambos casos;
  un `docker compose stop` manual se respeta hasta que vuelvas a hacer
  `up`.

### 8. Qué vive en el directorio de datos (backup / qué no compartir)

Todo lo persistente vive en `./.data/bot-edicion`:

| Ruta | Qué es | ¿Backup? | ¿Compartir? |
|---|---|---|---|
| `data/profiles.toml` | Definición de perfiles (host, puerto, modo, prefijo de nickname, lista de protegidos). | ✅ sí | ⚠️ revela la dirección de tu servidor — mejor no |
| `data/profiles/<nombre>/identity.age` | La identidad admin, cifrada con `age` (0600). | ✅ SÍ (más la clave maestra, guardada aparte) | ❌ NUNCA |
| `data/profiles/<nombre>/snapshots/` | Snapshots manuales + pre-snapshots automáticos (JSON; contraseñas guardadas como `password_set: true`). | ✅ sí | ⚠️ muestra la estructura de tu servidor |
| `data/profiles/<nombre>/audit.jsonl` | Rastro de auditoría (secretos redactados). | ✅ sí | ⚠️ ok si hace falta |
| `data/profiles/<nombre>/probes_state.json` | Registro de probes para barridos de huérfanas. | opcional | ❌ no |
| (no se genera ningún fichero de token — la key vive SÓLO en la env `BOT_EDICION_HTTP_TOKEN`, obligatoria desde 0.4.0) | — | — |

Tampoco compartas `BOT_EDICION_MASTER_KEY` (`.env`) — sin ella
`identity.age` no vale nada; con ella, la identidad es robada. `data/` es
todo el estado: copiar esa carpeta (más una copia de la clave maestra en
otro sitio) permite restablecer el despliegue en una máquina nueva.

### 9. Actualizaciones

Los datos persisten en `.data/bot-edicion` entre actualizaciones:

1. `git pull`
2. `docker compose up --build -d` desde la raíz del repo (reconstruye la
   imagen y recrea el contenedor; el volumen de datos intacto).
3. `docker compose ps` — espera `(healthy)`.

Nada más — no hay registry, así que `docker compose pull` no aplica.
Rollback = `git checkout <tag>` (un tag posterior al compose raíz) desde
la raíz y otra vez `docker compose up --build -d`. Si la versión nueva
cambia comportamiento, relee el changelog que la acompaña; tus perfiles,
identidad, snapshots e histórico de auditoría se conservan tal cual.

**Excepción — `v1.0.0`:** ese tag es anterior al compose raíz (no trae
`compose.yaml`), así que el rollback de arriba no le funciona. Desde la
raíz del proyecto, restaura el contenedor manual con la imagen cargada
en local `bot-edicion:1.0.0`:

```bash
docker rm -f bot-edicion
docker run -d --name bot-edicion --restart unless-stopped \
  --env-file .env -p 8765:8765 \
  -v ./.data/bot-edicion:/data -u 1000:1000 bot-edicion:1.0.0 serve
```

### 10. Cabecera `Authorization` errónea en el cliente

**Síntoma:** el cliente conecta pero cada petición recibe un `401` seco
(sin HTML, sin detalles JSON).

**Solución:** el cliente está enviando una cabecera vieja. Quítala de la
config del cliente — desde 0.4.0 la cabecera SIEMPRE se exige y debe ser
exactamente `Authorization: Bearer <valor>`, con el mismo valor de
`BOT_EDICION_HTTP_TOKEN` en `.env`. Reinicia el cliente tras el cambio.

### 11. Permiso denegado: qué permiso manda

**Síntoma:** una tool (o una fila de `probe_run`) falla con `2568
insufficient client permissions failed_permid=<id>` y quieres saber QUÉ
permiso faltó.

**Solución:** el `failed_permid` nombra el permiso EXACTO que faltó
(`permission_get` resuelve el id a su nombre); NUNCA trae el bit de
grant `0x8000`. Tabla comando → compuerta (evidencia:
`spikes/phase1-grant`, TeaSpeak 1.5.6):

| Comando | Lo que nombra `failed_permid` |
|---|---|
| `servergroupaddclient` / `servergroupdelclient` | la compuerta de cliente 202 `i_client_needed_permission_modify_power`, o 177 `i_server_group_member_add_power` (añadirse a SÍ mismo: 178 `i_server_group_self_add_power`) |
| `setclientchannelgroup` | 185 `i_channel_group_member_add_power` |
| `clientaddperm` (`SetClientPermission`) | la compuerta de cliente 202, o 197 `i_permission_modify_power` |
| `servergroupaddperm` / cualquier escritura a un GRUPO | 175 `i_server_group_modify_power` (compuerta), luego 197 `i_permission_modify_power` (techo de valor) |

Dos techos para recordar:

* **El techo del propio bot:** el bot admin no puede escribir VALORES
  superiores a su `i_permission_modify_power` (197) — en el fixture dev,
  75. Para valores mayores, sube ese permiso (y su grant) desde un
  cliente con más poder; la denegación vuelve como `2568` nombrando 197.
* **Los grants son de solo lectura:** la mitad grant de cada permiso
  (`id|0x8000`) se puede VER (`permoverview`; `perm_explain` la reporta
  como la fila "grant/needed: no decide") pero jamás se escribe ni se
  borra por el protocolo de cliente en TeaSpeak 1.5.6.

Síntomas propios de las probes:

* Un caso con `target` exige `probe_concurrency >= 2` en el perfil
  (actor y objetivo son dos conexiones simultáneas); con un límite menor
  el caso falla como UNA fila `(setup)` antes de que nadie se conecte.
* Membresías zombi tras una caída (bloquean `servergroupdel` con 4867
  "the target group isn't empty"): `probe_cleanup` / el barrido de
  huérfanas las quita ANTES del `clientdbdelete`.
