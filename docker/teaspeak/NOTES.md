# TeaSpeak local (dev) — docker/teaspeak

Fixture desechable para desarrollo (plan D15, tarea 0.0b). Binario **cerrado**
descargado en build-time; **jamás** copiar los binarios a ningún entregable.

## Origen del binario (verificado 2026-11-25)

| Campo | Valor |
|---|---|
| Versión elegida | **TeaSpeak Server 1.5.6** (amd64_stable, "latest" del repo) |
| URL exacta | `https://repo.teaspeak.de/server/linux/amd64_stable/TeaSpeak-1.5.6.tar.gz` |
| SHA-256 | `50ddd39e59c075137371ccde4c26c5930b33cc3a326230bd93d442efc57b7c9c` |
| Página fuente | Índice del repo oficial `https://repo.teaspeak.de/server/linux/amd64_stable/` (el patrón de URL lo confirmó `TeaSpeak/TeaDocker`, `server/debian.Dockerfile`) |
| Fecha verificación | 2026-11-25 |
| Nota 1.5.3 | 1.5.3 **no está publicado** (solo `1.4.22` y `1.5.6` en amd64_stable); la tarea permite "latest stable 1.5.x" |

El SHA-256 se verifica en cada build (`sha256sum -c` en el Dockerfile).

**Licencia:** software gratuito pero **cerrado**, sin redistribución permitida.
Uso exclusivamente dev/local en este proyecto; **no** embarcar en la imagen de
producción ni en el paquete `dist/` (la entrega no incluye este servicio).

## Decisiones y hallazgos de la puesta en marcha

- **Puertos:** UDP 9987 voz · TCP 10101 ServerQuery (sin uso, D7) · TCP 30303
  file transfer. Todos internos (sin `ports:` en compose); el dev container lo
  alcanza como `teaspeak:9987` UDP.
- **TeaWeb OFF** (`web.enabled: 0` en la plantilla): elimina el listener TCP
  9987 que el servidor levanta por defecto.
- **Error cosmético conocido:** en los logs aparece siempre
  `Failed to allocate network read event for voice server binding ...9987`.
  Es **no fatal**: los sockets UDP quedan bound y el servidor responde
  handshakes TS3INIT1 por UDP — verificado con una sonda Init0→Init1 tanto en
  host como desde otro contenedor de la red de compose (`teaspeak:9987`,
  reply de 32 bytes). Coincide con TeaSpeak issue #719 ("the server can be
  connected to normally"). La tarea 0.2 debe ignorar esas dos líneas.
- **Música:** `music.enabled` queda por defecto (ON) para que existan los
  permisos exclusivos (`b_client_music_create_temporary`, playlists...). Sin
  `ffmpeg` instalado, el provider FFMpeg falla al cargar (2 líneas de ERROR en
  cada arranque: ruido inofensivo); el provider YouTube sí carga.
- **Antiflood:** sin override (defaults por virtualserver). Límites de
  conexión por IP subidos (`voice.connect_limit: 100`,
  `voice.client_connect_limit: 10`) para el ramp destructivo de 0.4.
- **Librerías:** el tarball trae `libs/` (libssl.so.1.1, libcrypto.so.1.1,
  libsqlite3.so.0...) → bookworm-slim es suficiente (no hay que instalar
  OpenSSL 1.1 del sistema).
- **Estado mutable** (`/data`, bind a `./.data/teaspeak`): `config.yml`,
  `TeaData.sqlite` (+WAL), `InstanceLogs.sqlite`, `logs/`, `files/`,
  `crash_dumps/`, `certs/`, `query_ip_*.txt`, `admin_token.txt` (lo escriben
  los scripts ts-*).
  El binario corre con **CWD=/data**: los defaults relativos del config caen
  de forma natural en el volumen. Los únicos symlinks (creados por el
  entrypoint) apuntan a assets estáticos de solo lectura (`libs/`,
  `providers/`, `geoloc/`, `commanddocs/`, `resources/`, binario, versión).
  **Pitfall (custa horas):** symlinks del tipo `logs -> /data/logs` NO
  funcionan — el servidor ejecuta `mkdir()` sobre esas rutas relativas y se
  queda colgado para siempre en `Setting up logging` (futex, sin log file,
  sin DB). Tampoco sirven volúmenes por subdirectrio tipo TeaDocker sin
  cambiar el CWD. Si algún día se cambia esto, re-verificar el arranque.
  El `config.yml` real se copia de `config.template.yml` solo en el primer
  arranque; editar ahí, no en la plantilla, si algo cambia en runtime.
- **Crear `./.data/teaspeak` antes del primer `up`** con el usuario del host
  (uid 1000); si no, Docker la crearía con root (`ts-reset.sh` / `ts-token.sh`
  la crean siempre). Aceptación: `find . -user root` vacío.
- `restart: "no"`: el servicio es fixture; `ts-reset.sh` lo gestiona.

## Scripts (host)

- `scripts/ts-token.sh` — imprime el token del primer arranque y lo guarda en
  `./.data/teaspeak/admin_token.txt` (0600). Idempotente.
- `scripts/ts-reset.sh` — stop → wipe de `./.data/teaspeak` → up → espera el
  banner del token nuevo (<50 s) → guarda e imprime.

## Uso

```bash
docker compose -f compose.dev.yaml build teaspeak
docker compose -f compose.dev.yaml up -d teaspeak
scripts/ts-token.sh
# ... pruebas destructivas ...
scripts/ts-reset.sh   # estado de fábrica + token nuevo
```

## Notas para tareas posteriores (0.2 spike y siguientes)

- **Probe UDP en bash NO sirve** para verificar el puerto de voz: bash descarta
  los NUL del datagrama y `read -N` se queda esperando (falso TIMEOUT). Usar
  python/socket u otro cliente real; el paquete Init0 válido es:
  `"TS3INIT1" + 0x0065 (u16 BE) + 0x0000 + 0x00 + version u32 BE + 0x00 +
  timestamp u32 BE + random0(4) + 8×0x00` (34 bytes); el server contesta
  Init1 (32 bytes).
- **CUIDADO con `pkill -x TeaSpeakServer` en el host**: mata también el
  proceso del contenedor (mismo kernel). Parar el servicio con compose.
- El servidor corre como PID 1 y gestiona SIGTERM limpiamente (logs:
  "Got stop signal (SIGTERM)... Application suspend successful!").
- Para conectar desde el contenedor dev: host `teaspeak`, puerto UDP 9987.
  TeaWeb (TCP 9987) OFF; ServerQuery (TCP 10101) queda disponible por si se
  quiere depurar a mano (no se usa: D7).
- El token solo se imprime en la creación del primer virtual server. Tras
  `ts-reset.sh`, usar SIEMPRE el de `./.data/teaspeak/admin_token.txt`.
