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
| `xtask` | Tareas auxiliares: `qa`, `live`, `backup`, `dist`, `vendor` |
| `vendor/tsclientlib` | Fork con 10 parches sobre el upstream fijado (`vendor/VENDOR.lock`); qué es fuente y qué es generado en `vendor/README.md`, atribuciones y límites legales en `vendor/NOTICE` |

## Desarrollo

Todo el build/test corre dentro del contenedor dev (se recomienda Docker;
nada se instala en el host):

```bash
DC="docker compose -f compose.dev.yaml"

$DC run --rm dev cargo xtask qa      # fmt, check, clippy -D warnings, tests, cargo deny
$DC up -d teaspeak                   # fixture TeaSpeak local (teaspeak:9987, red compose)
$DC run --rm -e BOT_EDICION_LIVE_PROFILE=local dev cargo xtask live   # suites live
$DC run --rm dev cargo xtask backup  # backup a .backups/ (excluye secretos y datos vivos)
```

El fixture TeaSpeak se reinicia con `scripts/ts-reset.sh`. Los tests offline
van solos (`cargo test --workspace`); el proceso completo de release está
documentado en [docs/release.md](docs/release.md).

## Despliegue

La vía soportada es Docker con `deploy/compose.yaml` + `deploy/.env.example`
(guía paso a paso en [deploy/README.md](deploy/README.md)):

1. Copia ambos ficheros a una carpeta nueva (`compose.yaml`, `.env`) y dale
   permiso 600 al `.env`.
2. Genera la key Bearer OBLIGATORIA del endpoint MCP y fíjala como
   `BOT_EDICION_HTTP_TOKEN`: `openssl rand -hex 32`. Sin una key válida
   (≥32 caracteres) el servicio **se niega a arrancar**.
3. Para acceso remoto activa `BOT_EDICION_HTTPS_ONLY=true` y pon TU proxy
   reverse delante (nginx/Caddy/Cloudflare) terminando TLS y enviando
   `X-Forwarded-Proto: https`; acota los proxies de confianza con
   `BOT_EDICION_TRUSTED_PROXIES` (IPs/CIDRs). El bot nunca hace TLS.
4. `docker compose up -d && docker compose ps` → debe acabar en `(healthy)`.

## Conexión desde una IA

Endpoint MCP: `http://127.0.0.1:8765/mcp` (local; el puerto es
`BOT_EDICION_PORT`) o tu URL pública HTTPS detrás del proxy. Cabecera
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
[deploy/README.md](deploy/README.md). El enroll inicial se hace desde la
propia IA con `server_connect` usando una privilege key de Server Admin de
un solo uso (se consume y jamás se guarda ni se loguea).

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
| [deploy/README.md](deploy/README.md) | Guía de instalación y uso para quien despliega |
| [vendor/README.md](vendor/README.md) · [vendor/NOTICE](vendor/NOTICE) | El fork vendido: parches, regeneración y atribuciones |

## Licencia

Código propio bajo licencia dual **MIT OR Apache-2.0** ([LICENSE-MIT](LICENSE-MIT),
[LICENSE-APACHE](LICENSE-APACHE)): úsalo bajo la que prefieras. El fork de
`tsclientlib` incluido en `vendor/` conserva su licencia upstream; las
atribuciones de terceros y los límites legales están en `vendor/NOTICE`.
