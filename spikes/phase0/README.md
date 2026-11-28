# Spike FASE 0 — conexión GUEST + enrolamiento (tareas 0.2 y 0.3)

Demostración técnica para el GO/NO-GO del plan: prueba que el fork vendido de
`tsclientlib` (`vendor/tsclientlib`, decisión D3) puede conectar **como GUEST**
(sin privilege key) al servidor TeaSpeak local 1.5.6 (`teaspeak:9987` UDP) en
dos modos:

| Modo | Qué envía | Para qué |
|---|---|---|
| `ts3` | Handshake/defaults de TeamSpeak 3, sin flag | Camino base (fallback del plan, riesgo 1) |
| `teaspeak` | Flag `-teaspeak` en `clientinitiv` + `client_version`/`client_platform` de TeaClient | Camino TeaClient (D4) |
| `enroll` | Modo teaspeak + `servergroupsbyclientid` + `privilegekeyuse` (key del fixture) | Enrolamiento como Server Admin (tarea 0.3, D7) |
| `real-enroll` | Idem `enroll` contra el servidor REAL del usuario (0.3R) | Enrolamiento del EDITOR permanente con la key de un solo uso |
| `real-caps` | `permissionlist` en ambos modos + escrituras `[mcp-test]` contra el REAL (0.4R) | Comparación real vs local + smoke de escritura |

**No es código de producción** — es evidencia para la decisión. El código de
Fase 1 (`bed-conn`) rehará esto con tests y arquitectura propias.

## Uso

Todo dentro del contenedor dev (D13):

```bash
DC="docker compose -f compose.dev.yaml"
$DC run --rm dev cargo run -p phase0-spike -- --mode ts3 --stay-secs 60
$DC run --rm dev cargo run -p phase0-spike -- --mode teaspeak --stay-secs 60
$DC run --rm dev cargo run -q -p phase0-spike -- --mode enroll   # tarea 0.3
```

Argumentos:

```
--mode ts3|teaspeak|enroll  (default: teaspeak)
--address HOST:PORT         (default: teaspeak:9987)
--identity RUTA             (default: ./.data/phase0/identity.txt; se crea con 0600)
--nickname NICK             (default: [mcp-test] phase0-spike)
--stay-secs N               (default: 60; solo modos ts3/teaspeak)
--client-version V          (solo modos teaspeak/enroll; default: TeaClient 1.5.6-2 amd64)
--client-platform P         (solo modos teaspeak/enroll; default: Linux)
--token-file RUTA           (solo modo enroll; default: ./.data/teaspeak/admin_token.txt;
                             el valor NUNCA se loguea)
```

`RUST_LOG` controla el nivel de la evidencia (default
`tsclientlib=debug,tsproto=debug`, que loguea cada comando crudo IN/OUT
con `token=` redactado).

## Qué hace

1. Carga (o crea y guarda) la identidad en `--identity` en formato export de
   TS3 (`counterV…`), modo `0600` porque contiene material privado. **La misma
   identidad se usa en todos los modos** (mismo UID). Nunca imprime su contenido.
2. Conecta como GUEST. Si el server exige más nivel de identidad del que
   tenemos (initserver / error de validación), `tsclientlib` sube el nivel
   (proof-of-work) y reintenta solo; al final el spike re-guarda la identidad.
3. Imprime en stdout: versión/plataforma del server (initserver), árbol de
   canales (parent/order de channellist), nuestro cliente (clid, prefijo UID,
   nickname, grupos).
4. Imprime en stderr **una línea por cada evento/comando s2c** recibido
   (notificaciones + pings). Es la evidencia de conexión viva.
5. Tras `--stay-secs`, desconecta limpio (`clientdisconnect`) y sale 0; si algo
   falla, sale ≠ 0 con mensaje claro.
6. Modo `enroll`: ver la sección "Enrollment (0.3)".

## Evidencia del modo teaspeak

Con el flag, la respuesta del server al `clientinitiv` (initivexpand2) incluye
`teaspeak=1`; el parche del fork (`vendor/patches/`) lo parsea y lo loguea, y
aparece en stderr. El criterio de aceptación de la tarea exige verlo.

## Resultado esperado (resumen de la evidencia)

Ver el informe de esta tarea (report de 0.2) — este spike es el artefacto que
la produce: 3 ciclos conectar/desconectar por modo y 60 s conectado sin errores
de parseo ni de handshake.

## Resultado obtenido (2026-11-25, TeaSpeak 1.5.6 local)

Ambos modos conectan como GUEST (sin token), 3 ciclos + 60 s cada uno, exit 0:

* Servidor: `TeaSpeak 1.5.6 [Build: 1622030009]`, plataforma `Linux`.
* Modo `ts3`: handshake pre-3.1 (parche 0002); grupos de guest `11`/`14`.
* Modo `teaspeak`: `initivexpand … teaspeak=1` (evidencia del modo), login
  `handshakebegin`/`handshakeindentityproof` (parche 0004) y `clientinit`
  con `client_version=TeaClient 1.5.6-2 amd64`/`client_platform=Linux`
  aceptados (el server responde `client_type_exact=5`).
* Logs de evidencia completos en `./.data/phase0/final_stay_*.err`.

## Enrollment (0.3)

`--mode enroll` enrola la identidad del spike como **Server Admin** en el
fixture local consumiendo la privilege key por el protocolo de cliente
(sin ServerQuery), lo verifica con una RE-conexión y escribe
`./.data/phase0/enrollment.json`:

```bash
DC="docker compose -f compose.dev.yaml"
$DC run --rm dev cargo run -q -p phase0-spike -- --mode enroll \
    [--address teaspeak:9987] [--identity ./.data/phase0/identity.txt] \
    [--token-file ./.data/teaspeak/admin_token.txt]
```

La key se lee del `--token-file` solo dentro del programa; nunca se loguea
(ni en stderr ni en errores ni en el JSON). El fork redacta `token=<valor>`
en el log de comandos (parche 0006) y el spike solo imprime ruta y longitud.

### Formato exacto en el cable (TeaSpeak 1.5.6, evidencia 2026-11-25)

`>` = cliente→server, `<` = server→cliente (strings crudos del log; los
`\\s` son espacios escapados del protocolo TS3):

```text
# grupos de un cldbid (guest: solo tiene el grupo IMPLÍCITO por defecto)
> servergroupsbyclientid cldbid=4 return_code=0
< error id=1281 msg=sql\sempty\sresult\sset return_code=0
# (por eso "grupos antes" se toma del Book: {11} + channel group 14)

# consumo de la key (valor redactado por el parche 0006)
> privilegekeyuse token=<redacted> return_code=2
< notifyclientupdated clid=2 client_talk_power=75
< notifyclientupdated clid=2 client_servergroups=9
< error id=0 msg=ok return_code=2

# grupos del mismo cldbid ya admin
> servergroupsbyclientid cldbid=4 return_code=3
< notifyservergroupsbyclientid name=Server\sAdmin sgid=9 cldbid=4
< error id=0 msg=ok return_code=3

# reconexión con la MISMA identidad: el burst ya trae el grupo admin
< notifyclientupdated clid=2 client_servergroups=9 client_channel_group_id=14

# reúso de la key YA consumida (enviado sin return_code)
> privilegekeyuse token=<redacted>
< error id=3857 msg=token\shas\sreached\sits\suse\slimit
```

Resultado de la ejecución limpia (tras `scripts/ts-reset.sh`):
`groups_before=[11]` (Book), `groups_after=[9 (Server Admin)]`,
`groups_after_reconnect=[9]`, `token_command=privilegekeyuse`
(`tokenuse` no hizo falta: el server acepta `privilegekeyuse`),
`token_reuse_error={id:3857, msg:"token has reached its use limit"}`.

### Hallazgos (0.3)

* **TeaSpeak ecoa `return_code` en las respuestas `error`**: la correlación
  por `return_code` de tsclientlib funciona tal cual (ver patrón abajo).
* **`servergroupsbyclientid` como guest** devuelve `error id=1281
  (DatabaseEmptyResult)` porque el grupo por defecto (Guest, sgid 11) es
  IMPLÍCITO: no está en la tabla cliente↔grupo. El Book
  (`notifycliententerview`/`notifyclientupdated`) sí lo muestra.
* **Respuesta de `clientinfo`**: TeaSpeak contesta con el comando
  **`notifyclientinfo`** (no `clientinfo` como TS3), con campos que el
  parser de tsdeclarations no toleraría tal cual (`client_platform=8`,
  `client_output_muted=hidden`). El fork la descarta como comando
  desconocido (parche 0005): queda solo como evidencia cruda en el log.
  El whoami-equivalente del spike es `clientinfo` (log crudo) + Book.
* **Error TeaSpeak propio**: `id=3857` (0x0F11, key ya consumida) NO existe
  en el enum de errores de TS3; sin parche, ts_bookkeeping no parsea el
  `error` entero y el `return_code` pendiente queda como timeout silencioso.
  Parche 0007 lo añade a `Errors.csv`.
* **`notifytokenused`**: TeaSpeak 1.5.6 NO lo emite al usar la key (TS3 lo
  difunde); la actualización llega como `notifyclientupdated
  client_servergroups=…` unicast.
* La asignación de grupos del Book SÍ se actualiza con
  `notifyclientupdated` (`client_servergroups`), incluida la propia
  reconexión.

### Enviar comandos arbitrarios y esperar su resultado (CRÍTICO para 0.4)

Dos formas, ambas terminan en `OutCommandExt::send_with_result` (añade
`return_code=N` y devuelve un `MessageHandle`); la respuesta llega como
`StreamItem::MessageResult(handle, Ok|Err(CommandError))` al sondear
`con.events()`. Con comandos en serie, la respuesta de tipo notify llega
antes del `error` y se captura en el mismo bucle:

```rust
use tsclientlib::messages::OutMessageTrait;
use tsclientlib::{InMessage, OutCommandExt, StreamItem};
use tsproto_packets::packets::{Direction, Flags, OutCommand, PacketType};

// (a) comando DECLARADO en tsdeclarations (tipado; viene de ts-bookkeeping)
use tsclientlib::messages::c2s::OutServerGroupsByClientIdRequestPart;
let handle = OutServerGroupsByClientIdRequestPart { client_db_id }
    .send_with_result(&mut con)?;          // servergroupsbyclientid cldbid=N

// (b) comando CRUDO cualquiera (0.4: familias de comandos, permoverview…)
let mut cmd = OutCommand::new(Direction::C2S, Flags::empty(), PacketType::Command, "permoverview");
cmd.write_arg("cid", &cid);
let handle = cmd.send_with_result(&mut con)?;   // OutCommand: OutMessageTrait

// esperar la respuesta (notifies primero, error correlado después)
loop {
    let item = con.events().next().await.unwrap()?;   // sondear SIEMPRE
    match item {
        StreamItem::MessageEvent(InMessage::PermOverview(msg)) => { /* datos */ }
        StreamItem::MessageResult(h, res) if h == handle => break match res {
            Ok(()) => /* error id=0 */,
            Err(e) => /* e.error (TsError), e.missing_permission */,
        },
        _ => {} // resto de eventos: log/descartar
    }
}
```

Notas para 0.4: (1) el crate del spike depende de
`vendor/tsclientlib/utils/tsproto-packets` (path) para poder nombrar
`OutCommand`; (2) con `return_code` la librería se queda SOLO con el id del
error (el `msg` se pierde) — si se necesita el msg exacto, enviar SIN
return_code (`send`) y leer el `InMessage::CommandError` que llega como
`MessageEvent`; (3) un `error` con id desconocido por el enum rompe el
parseo completo (parche 0007 + `Errors.csv` según se descubran más); (4)
respuestas no-notify (`clientinfo`…, TeaSpeak las prefija con `notify`)
tampoco parsean: quedan como comando desconocido.

### Parches del fork añadidos por 0.3

* `0006-redact-token-values-in-command-logging.patch`: redacta `token=<valor>`
  en el log de comandos/paquetes (D7: keys jamás en logs).
* `0007-add-teaspeak-error-codes.patch`: añade el error propio de TeaSpeak
  `0x0F11 token_use_limit_reached` (y el patrón para ir añadiendo más).

Verificación: `cargo xtask vendor` es idempotente con 0001–0007 y el spike
(funciona en ambos modos) se reconstruye y ejecuta tras regenerar.

### Artefactos de 0.3

* `./.data/phase0/enrollment.json` — resultado estructurado.
* `./.data/phase0/enroll.out` / `enroll.err` — salida completa de la
  ejecución limpia (wire logs con el token redactado).
* La identidad de `./.data/phase0/identity.txt` (0600) queda enrolada como
  Server Admin (sgid 9) en el fixture ACTUAL — no ejecutar `ts-reset.sh`
  después sin repetir el enrolamiento.

## Caps (tarea 0.4)

`--mode caps` ejecuta la matriz de capacidades A–L contra el fixture con la
identidad YA enrolada (0.3) y produce los artifacts reales del proyecto:

```bash
DC="docker compose -f compose.dev.yaml"
$DC run --rm dev cargo run -q -p phase0-spike -- --mode caps --client-mode teaspeak
$DC run --rm dev cargo run -q -p phase0-spike -- --mode caps --client-mode ts3   # idem en modo TS3
```

Salidas (se regeneran en CADA ejecución, con TODO el histórico de
`caps_*.json` que haya en `./.data/phase0/`):

* `docs/capabilities.md` — veredicto por familia/comando en ambos modos,
  sintaxis exacta, respuestas crudas REDACTADAS (token/UID/IP → `REDACTED`),
  antiflood, límite por IP y negativas.
* `docs/mode-comparison.md` — comparación de modos (permissionlist,
  perms exclusivos legibles/escribibles, formatos).
* `data/live/permissionlist_1.5.6_<modo>.json` — lista de permisos viva
  (nombre, permid, descripción, límites `group_id_end`).
* `crates/bed-conn/tests/fixtures/*.txt` — fixtures crudos por familia de
  notificación (redactados; los de modo ts3 llevan sufijo `_ts3`).
* `./.data/phase0/caps_<modo>.json` — evidencia completa de la ejecución.

Disciplina (dura): toda entidad creada lleva el prefijo `[mcp-test]`; el
guard (`src/caps/guard.rs`) rechaza EN CÓDIGO cualquier escritura fuera de
regla (default-deny) antes de enviarla; `serveredit` solo reescribe el
valor ACTUAL; al final se borra TODO y se VERIFICA con listados frescos
(channellist/servergrouplist/channelgrouplist/tokenlist/clientdblist) que
queda CERO. Salida ≠ 0 si algo queda.

### Hallazgos de 0.4 (los que Fase 1/2 deben asumir)

1. **`channellist` NO existe como comando de cliente** (`error id=256
   command not found`): el árbol solo llega en el burst de conexión o vía
   notificaciones (`notifychannelcreated`); `servergrouplist` y
   `channelgrouplist` SÍ existen. `serverinfo`/`hostinfo` tampoco existen.
2. **Respuestas multiparte**: a un comando con partes `|` TeaSpeak responde
   UNA línea `error` con una parte por cada parte del comando (solo la
   primera lleva `return_code`). La librería emite un `MessageResult` por
   parte: el primero puede ser `Ok` aunque otra parte falle.
3. **Listas vacías = `error id=1281 sql empty result set`** (clientpermlist,
   tokenlist vacíos, clientdbfind sin coincidencias), no un notify vacío.
4. **clientdbfind es coincidencia EXACTA de nickname** (pattern=`[mcp-test]`
   → 1281 aunque existan filas `[mcp-test] xxx`); para enumerar usa
   `clientdblist`.
5. **El cid de un channelcreate llega en `notifychannelcreated`** (con el
   nombre: verifícalo); la respuesta contiene además notificaciones ajenas
   con args `cid=` que apuntan a otros canales (nos dio un cid falso=4).
   Los ids nuevos se resuelven por diff de listados con verificación de
   prefijo, no por buscar el arg a ciegas.
6. **`error id=521 too many clones already connected
   extra_msg=…(ip)`**: el server limita conexiones «clon» por IP contando
   las conexiones co-IP VIVAS que se unieron hace menos de ~11–31 s
   (K2: rechazado a +1/+6/+11 s del probe y según el run también a +21 s,
   aceptado a +21/+31 s; desconectar la co-IP libera el hueco AL INSTANTE
   — guest aceptado 45 ms después de desconectar al admin). tsclientlib
   envía un hardware id FIJO por defecto para todas las conexiones: el
   runner usa un hwid distinto por sesión. SA no está limitado (9
   conexiones simultáneas OK). Además, bajo churn de conexiones TeaSpeak
   también rechaza con **`error id=518 not logged in`** (visto 1 vez en
   K, run caps_run12): los probes de Fase 4 deben reintentar con backoff
   ante 521 y 518.
7. **Modo TS3 cambia la GRAFÍA de 43 permisos**: `permission_mapping.txt`
   del server mapea nombres por tipo de cliente y en modo ts3 llegan con
   un U+0332 insertado (`b_client_̲music_create_temporary`). La ESCRITURA
   con el nombre limpio funciona igual. Normaliza antes de comparar.
8. **El server se queda «sordo» ~30 s tras una tormenta de conexiones**
   (K: 14 conexiones seguidas): paquetes sin ACK, `Dropping command packet
   … underflow` del lado del server y resends ×32 del cliente hasta que
   la librería reconecta sola. La limpieza final reintenta los borrados.
9. **Antiflood**: SA tiene `b_client_ignore_antiflood`; incluso un GUEST
   sostuvo 96 cmd/s (255 comandos) sin error. El rate limiter de 1.3 debe
   ser conservador por diseño, no por el server.
10. **Tokens**: `privilegekeyadd` (sintaxis TS3) OK; `tokenadd` con
    `action_type` devuelve `1538 invalid parameter` PERO crea el token
    (llega en `notifytokenadd` con su valor) y el borrado funciona.
11. **serveredit** acepta reescribir el mismo valor sin cambios
    (id=0); `channeledit channel_maxclients=notanumber` → `error id=1283
    sql no modifications` (parsea el número inválido como «sin cambios»,
    no hay error de parámetro).
12. **2568 lleva `failed_permid`** con el permiso que FALLÓ (no siempre el
    obvio: channelcreate como guest falla por `i_channel_max_depth`
    (83), servergroupaddperm por `i_server_group_modify_power` (175)); el
    permid → nombre se resuelve con el permissionlist capturado.

### Parches del fork añadidos por 0.4

* `0008-expose-raw-incoming-commands.patch`: `ConnectOptions::
  raw_command_events(bool)` emite `StreamItem::RawCommand(contenido)` por
  cada paquete de comando entrante ANTES de parsearlo (respuestas que las
  declaraciones TS3 no pueden parsear: notifypermissionlist sin
  group_id_end por parte, notifyclientinfo con valores raros, respuestas
  planas tipo `cid=16`), y `Error::ConnectTs` conserva el `msg=` del
  rechazo del handshake (necesario para capturar el 521 exacto).
  El contenido NO se redacta: el runner redacta antes de persistir.
* `0009-connect-ts-extra-message.patch`: `Error::ConnectTs` conserva
  también el `extra_msg=` del rechazo (el 521 lleva
  `too many clones already connected (ip)` — identifica el check de
  clones por IP).

Verificación: `cargo xtask vendor` idempotente con 0001–0009 y el spike se
reconstruye y conecta tras regenerar (evidencia en
`./.data/phase0/caps_run*.err`).

## Servidor real (tareas 0.3R y 0.4R)

`--mode real-enroll` y `--mode real-caps` trabajan contra el servidor REAL
del usuario. Coordenadas y privilege key llegan por el ENTORNO del
contenedor dev (`.env` → `env_file`): `BOT_EDICION_REAL_HOST`,
`BOT_EDICION_REAL_PORT` y `BOT_EDICION_PRIVILEGE_KEY` (solo real-enroll).
La key se lee DENTRO del programa, se envía una ÚNICA vez y jamás se
loguea ni se persiste (el fork redacta `token=` del log de comandos,
parche 0006; el módulo `real` redacta su cinta cruda antes de imprimir
o escribir cualquier artifact).

```bash
DC="docker compose -f compose.dev.yaml"
# 0.3R — CONSUME LA KEY (una sola vez, no hay reintento):
$DC run --rm dev cargo run -q -p phase0-spike -- --mode real-enroll \
    2>./.data/phase0/real_enroll.err >./.data/phase0/real_enroll.out
# 0.4R — solo tras 0.3R (no usa la key):
$DC run --rm dev cargo run -q -p phase0-spike -- --mode real-caps \
    2>./.data/phase0/real_caps.err >./.data/phase0/real_caps.out
```

`--address`/`--identity` se ignoran en estos modos: la dirección viene
del entorno y la identidad es SIEMPRE `./.data/phase0/real_identity.txt`
(0600, formato export TS3). El nickname debe llevar el prefijo
`[mcp-test]` (default: `[mcp-test] phase0-spike`).

### real-enroll (0.3R)

1. Crea una identidad FRESCA (nunca la del fixture local; si el archivo ya
   existe, lo reutiliza: es la identidad de un intento anterior).
2. Conecta como GUEST probando `teaspeak` y, si falla, `ts3` (registra el
   modo que funcionó y el error exacto del otro). Si el server exige un
   nivel de identidad, el fork lo sube (proof-of-work, tope 20: por encima
   PARARÍA sin consumir la key).
3. Grupos ANTES (`servergroupsbyclientid`, con fallback al Book porque
   como guest puede devolver `error id=1281 sql empty result set`).
4. `privilegekeyuse token=<key del env>` con `return_code`: si el server
   la rechaza, el run PARA sin ninguna escritura ni comando alternativo.
5. Grupos DESPUÉS, desconexión limpia y RE-conexión con la misma
   identidad (persistencia del grupo Server Admin).
6. Escribe `./.data/phase0/real_enrollment.json` (host, puerto, versión,
   modo, uid_prefix, cldbid, grupos antes/después/reconexión, timestamp;
   SIN ningún secreto).

### real-caps (0.4R)

1. `permissionlist` en vivo en AMBOS modos de cliente →
   `data/live/permissionlist_<ver>_<modo>.json` (misma forma que las
   capturas locales; el slug lleva la build o el sufijo `-real` para no
   pisar JAMÁS los `permissionlist_1.5.6_*.json` del fixture).
2. Comparación contra el local 1.5.6 (cuentas, diferencias de conjuntos
   con nombres normalizados U+0332, grafía por modo) APPENDIXADA a
   `docs/mode-comparison.md` como sección «## Servidor real» (la
   regeneración del doc por `--mode caps` la conserva).
3. Smoke de escritura MÍNIMO con el guard de caps activo (rol `Admin`,
   default-deny): `servergroupadd [mcp-test] R-grp` + lote de 4 permisos
   en UN comando (dos normales, `b_client_music_create_temporary` si
   existe en el real y `b_playlist_create`) + read-back
   `servergrouppermlist -permsid` + borrado; `channelcreate
   [mcp-test] R-chan` + hijo `R-sub` (top-level + `channelmove`) +
   `channeladdperm`/read-back/`channeldelperm` + borrado hijo-primero.
   SIN tokens, SIN serveredit, SIN clientdbdelete, SIN pruebas de
   antiflood/IP contra el real.
4. Limpieza: barrido de restos, escaneos FRESCOS (channellist/Book,
   `servergrouplist`, `channelgrouplist`) exigiendo CERO `[mcp-test]` y
   reconexión final que demuestra que el enrolamiento sigue vivo.
5. Escribe `./.data/phase0/real_caps.json` (records con respuestas
   crudas REDACTADAS).

El rol `RealEnroll` del guard (`src/caps/guard.rs`) es la única vía por
la que el spike puede enviar `privilegekeyuse` con una key que NO creó:
la del entorno, una sola vez, en 0.3R.
