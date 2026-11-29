# Bot Edicion — servidor MCP de administración para TeaSpeak/TS3

Bot Edicion es un servidor MCP (Model Context Protocol, transporte *Streamable
HTTP*) que administra servidores TeaSpeak y TeamSpeak 3 **como un cliente
normal por UDP** — nunca vía ServerQuery, sin plugins ni acceso a la máquina
del servidor. Un cliente de IA (Claude Desktop, Claude Code, Cursor, VS Code,
OpenCode…) se conecta al endpoint MCP y administra el servidor a través de
**40 tools bilingües EN/ES**: canales, grupos, los 5 niveles de permisos,
privilege keys, snapshots/plantillas y pruebas de permisos con clientes probe
desechables.

Características clave:

* **40 tools MCP bilingües** (lectura, cambios, catálogo, seguridad, probes)
  + 2 recursos de catálogo; descripciones, ejemplos y errores siempre en EN
  y ES.
* **Guards fijas G1–G5** compiladas en el binario: el canal por defecto y sus
  ancestros no se borran (G1); los grupos Server Admin sólo los gestiona la
  CLI, jamás la IA (G2); el bot no puede bloquearse a sí mismo (G3); los
  probes de prueba jamás reciben grupos protegidos (G4); el modo test exige
  prefijos `[mcp-test]` (G5). Una llamada bloqueada nunca llega al servidor.
* **Snapshots + restore**: captura completa del estado del servidor (canales,
  grupos, los 5 niveles de permisos, miembros) antes de cambios grandes;
  pre-snapshot automático (`auto-<ts>.json`) antes de cada operación
  destructiva; diff estructural y restauración documentada.
* **Auditoría por perfil** con secretos redactados antes de escribirse.
* **Catálogo de permisos embebido**, construido desde el `permissionlist`
  en vivo de cada servidor: buscable por nombre o descripción en EN/ES.

## Arquitectura

Workspace de Rust (edición 2024; toolchain fijada en `rust-toolchain.toml`):

| Componente | Papel |
|---|---|
| `crates/bed-conn` | Conexión cliente UDP TS3/TeaSpeak sobre el fork de `tsclientlib` (hwid por sesión, antiflood propio, veredictos de error canónicos) |
| `crates/bed-core` | Núcleo: modelos, catálogo de permisos, guards, snapshots/restore, auditoría |
| `crates/bot-edicion` | Binario: las 40 tools MCP, servidor HTTP con auth Bearer y CLI (`enroll`, `serve`, `protect`, `token`, `health`, …) |
| `xtask` | Tareas auxiliares: `qa`, `live`, `backup`, `vendor` |
| `vendor/tsclientlib` | Fork con 10 parches sobre el upstream fijado (`vendor/VENDOR.lock`); qué es fuente y qué es generado en `vendor/README.md`, atribuciones y límites legales en `vendor/NOTICE` |

## Desarrollo

Todo el build/test corre dentro del contenedor dev (se recomienda Docker;
nada se instala en el host):

```bash
DC="docker compose -f dev.compose.yml"

$DC run --rm dev cargo xtask qa      # fmt, check, clippy -D warnings, tests, cargo deny
$DC up -d teaspeak                   # fixture TeaSpeak local (teaspeak:9987, red compose)
$DC run --rm -e BOT_EDICION_LIVE_PROFILE=local dev cargo xtask live   # suites live
$DC run --rm dev cargo xtask backup  # backup a .backups/ (excluye secretos y datos vivos)
```

El fixture TeaSpeak se reinicia con `scripts/ts-reset.sh`. Los tests offline
van solos (`cargo test --workspace`); el proceso completo de release está
documentado en [docs/release.md](docs/release.md).

## Despliegue

La vía soportada es Docker Compose estilo n8n con el `compose.yaml` de la
RAÍZ del repo, que lee el `.env` de la raíz (plantilla `.env.example`;
guía paso a paso en [docs/deploy.md](docs/deploy.md)). El compose define
`container_name: bot-edicion`, construye la imagen desde
`docker/Dockerfile`, inyecta las variables del `.env` por `environment:`
con `${...}`, publica el puerto `"${PORT}:${PORT}"` (lo elige
`BOT_EDICION_PORT` del `.env`) en todas las interfaces y guarda el estado
en `./.data/bot-edicion` (usuario 1000:1000, root filesystem read-only,
`cap_drop: ALL`, `no-new-privileges`, `init`, `restart: always` y
healthcheck incluidos):

1. Copia la plantilla y dale permiso 600: `cp .env.example .env && chmod
   600 .env` (la plantilla ya trae `PORT=8765` y `HTTPS_ONLY=true`).
2. Genera la key Bearer OBLIGATORIA del endpoint MCP y fíjala como
   `BOT_EDICION_HTTP_TOKEN`: `openssl rand -hex 32`. Sin una key válida
   (≥32 caracteres) el servicio **se niega a arrancar**.
3. Para acceso remoto deja `BOT_EDICION_HTTPS_ONLY=true` y pon TU proxy
   reverse delante (nginx/Caddy/Cloudflare) terminando TLS y enviando
   `X-Forwarded-Proto: https`; acota los proxies de confianza con
   `BOT_EDICION_TRUSTED_PROXIES` (IPs/CIDRs). El bot nunca hace TLS.
4. Arranca y comprueba: `doco-up` (= `docker compose up --build -d`) y
   `docker compose ps` → debe acabar en `(healthy)`.

Operación diaria (el alias `doco-up` del dueño es exactamente el paso 4
más el tail de logs):

```bash
doco-up                             # arrancar / actualizar
docker compose logs -f --tail 100   # seguir el log
docker compose restart              # reiniciar
docker compose down                 # parar (los datos siguen en ./.data/bot-edicion)
```

No hay registry ni imagen publicada: `docker compose pull` no aplica — la
imagen se construye en local en cada arranque. Actualizar producción =
`git pull && doco-up`; volver atrás = `git checkout
<tag> && docker compose up --build -d` (sólo tags posteriores al compose
raíz; `v1.0.0` se restaura con el contenedor manual de
[docs/troubleshooting.md](docs/troubleshooting.md)).

## Conexión desde una IA

Endpoint MCP: `http://127.0.0.1:8765/mcp` (local; el compose publica el
puerto `"${PORT}:${PORT}"` elegido por `BOT_EDICION_PORT` en el `.env`) o
tu URL pública HTTPS detrás del proxy. Cabecera
SIEMPRE: `Authorization: Bearer <TU-KEY>` con la key de
`BOT_EDICION_HTTP_TOKEN`.

Ejemplo con OpenCode (`opencode.json`):

```json
{
  "mcp": {
    "bot-edicion": {
      "type": "remote",
      "url": "https://<tu-dominio>/mcp",
      "headers": {
        "Authorization": "Bearer <TU-KEY>"
      }
    }
  }
}
```

Configuración concreta para otros clientes (Claude Desktop/Code, Cursor,
VS Code, stdio, MCP Inspector) y quickstart de primera sesión:
[docs/deploy.md](docs/deploy.md). El enroll inicial se hace desde la
propia IA con `server_connect` usando una privilege key de Server Admin de
un solo uso (se consume y jamás se guarda ni se loguea).

## Probar quién puede dar rangos y permisos

Cada caso de `probe_run` levanta un cliente probe REAL y desechable
(`Bot Edicion (TESTER-…)`), le asigna los `as_server_groups` (sgids tal
cual, copiados de `group_list`) e intenta las acciones en orden con su
propia conexión; la tabla de salida compara TU predicción (`expect`:
`allowed` / `denied` / `any` por acción) con lo que el servidor respondió,
y al final limpia todo (con barrido de huérfanas como red de seguridad).
Dos piezas opcionales del caso amplían el alcance:

* **`target`**: un SEGUNDO probe desechable sobre el que recaen las
  acciones de rangos/permisos (exige `probe_concurrency >= 2` del
  perfil; si no, el caso devuelve una fila `(setup)` y no conecta a
  nadie).
* **`scratch_group`**: un grupo de servidor temporal que crea y borra el
  runner (opcionalmente COPIA de otro con `copy_from`); lo usa
  `SetGroupPermission`.

Las cinco acciones de rangos/permisos y qué prueba cada una:

| Acción | Comando en el cable | Qué prueba |
|---|---|---|
| `AddToServerGroup` | `servergroupaddclient` | si el actor puede DAR ese rango al target |
| `RemoveFromServerGroup` | `servergroupdelclient` | si el actor puede QUITAR ese rango |
| `SetChannelGroup` | `setclientchannelgroup` | si el actor puede asignar ese grupo de CANAL al target |
| `SetClientPermission` | `clientaddperm` | si el actor puede escribir ese permiso al cliente target |
| `SetGroupPermission` | `servergroupaddperm` (sobre el scratch) | si el actor puede escribir ese permiso en un GRUPO |

Ejemplo JSON (una probe "moderador" contra un target pelado y un scratch
vacío; los nombres de grupo aceptan nombre exacto o sgid):

```json
{"cases":[{"name":"moderador","as_server_groups":[38],"target":{"as_server_groups":[]},
"scratch_group":{},"actions":[{"AddToServerGroup":{"group":"Member"}},
{"SetClientPermission":{"name":"i_client_talk_power","value":40}},
{"SetGroupPermission":{"name":"b_channel_create_temporary","value":1}}],
"expect":["allowed","denied","denied"]}],"lang":"es"}
```

El modelo REAL de compuertas (evidencia del spike
`spikes/phase1-grant` sobre el fixture TeaSpeak 1.5.6; la comparación es
`>=` — alcanzar basta, 75 vs 75 pasa — y `failed_permid` nombra SIEMPRE
el permiso exacto que faltó):

| Operación | La rige | Contra |
|---|---|---|
| Dar/quitar un rango de servidor | `i_server_group_member_add_power` (177) | `i_server_group_needed_member_add_power` (179) del grupo |
| Auto-asignarse un rango | `i_server_group_self_add_power` (178) | needed del grupo |
| Asignar un grupo de canal | `i_channel_group_member_add_power` (185) | needed equivalente |
| Escribir permisos a un CLIENTE | `i_client_permission_modify_power` (201) | `i_client_needed_permission_modify_power` (202) del objetivo (misma compuerta para `servergroupaddclient`/`delclient`) |
| El VALOR escrito en un grupo | techo = `i_permission_modify_power` (197) de quien escribe | por encima → `2568/197` (también para el bot admin) |
| Tocar un grupo de servidor (addperm/delperm) | `i_server_group_modify_power` (175) | needed del grupo |

Y una regla que sorprende: la mitad **grant** de cada permiso (bit
`0x8000`) es de SOLO LECTURA por el protocolo de cliente en TeaSpeak
1.5.6 — `perm_explain` la muestra como la fila "grant/needed: no decide"
pero no hay forma de escribirla ni borrarla. La tabla comando → permiso
de cada denegación `2568` está en
[docs/troubleshooting.md](docs/troubleshooting.md) (§"Permiso denegado").

## Seguridad

* La key Bearer es **obligatoria** por HTTP: no hay forma de desactivarla;
  stdio no abre puertos. El valor jamás se imprime, loguea ni audita.
* Modo *sólo-HTTPS*: exige `X-Forwarded-Proto: https` desde un proxy de
  confianza (CIDR); una cabecera falsificada desde una IP no confiable
  recibe un 403 seco y nada se procesa.
* La privilege key del TS3 se consume una vez y **jamás se almacena ni se
  loguea**; la identidad admin del bot viaja cifrada (age) en el volumen de
  datos; la auditoría redacta los secretos antes de escribirlos.
* Toda operación destructiva escribe un pre-snapshot automático antes de
  ejecutarse; `snapshot_restore` es la vuelta atrás documentada.
* Guards G1–G5 se interponen delante de toda escritura desde cualquier
  camino (tools, restores, probes); la IA no puede desactivarlas.

Modelo de amenazas, riesgos residuales y endurecimiento operativo:
[docs/security.md](docs/security.md).

## Documentación

| Documento | Contenido |
|---|---|
| [docs/tools.md](docs/tools.md) | Referencia completa de las 40 tools y los 2 recursos de catálogo |
| [docs/security.md](docs/security.md) | Seguridad: modelo de amenazas y endurecimiento |
| [docs/troubleshooting.md](docs/troubleshooting.md) | Problemas comunes y su solución |
| [docs/release.md](docs/release.md) | Proceso de release y changelog |
| [docs/capabilities.md](docs/capabilities.md) | Matriz de capacidades del protocolo (evidencia Fase 0) |
| [docs/mode-comparison.md](docs/mode-comparison.md) | Comparación de modos `teaspeak` vs `ts3` |
| [docs/phase0-report.md](docs/phase0-report.md) | Informe GO/NO-GO de la Fase 0 |
| [docs/deploy.md](docs/deploy.md) | Guía de instalación y uso para quien despliega |
| [vendor/README.md](vendor/README.md) · [vendor/NOTICE](vendor/NOTICE) | El fork vendido: parches, regeneración y atribuciones |

## Licencia

Código propio bajo licencia dual **MIT OR Apache-2.0** ([LICENSE-MIT](LICENSE-MIT),
[LICENSE-APACHE](LICENSE-APACHE)): úsalo bajo la que prefieras. El fork de
`tsclientlib` incluido en `vendor/` conserva su licencia upstream; las
atribuciones de terceros y los límites legales están en `vendor/NOTICE`.
