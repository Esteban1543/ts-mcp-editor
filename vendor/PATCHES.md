# PATCHES.md — fork de `tsclientlib` (D3)

Este directorio contiene un **fork** de
[ReSpeak/tsclientlib](https://github.com/ReSpeak/tsclientlib) fijado al commit
`ee3bc6f45a7137db7793ba5593a321df400d53e5` (ver `VENDOR.lock`). Sin `git` en el
proyecto, **los parches de `vendor/patches/` son la fuente de la verdad del
fork**: `vendor/tsclientlib/` es un árbol GENERADO (tarball del commit fijado +
parches aplicados con `patch -p1` en orden léxico, ver `README.md`).

Cada parche documenta: propósito, qué cambia dentro del fork, por qué existe
(evidencia) y su riesgo de mantenimiento. Evidencia citada:

- `docs/phase0-report.md` — informe de decisión de FASE 0 (GO).
- `docs/capabilities.md` / `docs/mode-comparison.md` — matriz de capacidades y comparación de modos.
- `spikes/phase0/` — spike ejecutable que hizo las pruebas EN VIVO contra TeaSpeak 1.5.6 local y 1.4.22 real.
- `crates/bed-conn/tests/vendor_compat.rs` — tests OFFLINE de las conductas del fork testables sin servidor.

Tabla resumen (detalle por parche más abajo):

| Parche | Cambio | Prueba offline | Evidencia en vivo |
|---|---|---|---|
| 0001 | datos tsdeclarations | compila el fork (implícito) | build de Fase 0 |
| 0002 | handshake pre-3.1 (initivexpand) | no testable offline (cripto/red) | spike 0.2/0.4: conexión en ambos servidores y modos |
| 0003 | flag `-teaspeak` | `vendor_compat`: formato cable de `OutC2SInit4` + API `ConnectOptions` | spike 0.2b: servidor responde `teaspeak=1` |
| 0004 | login TeaSpeak (handshakebegin/proof) | no testable offline (ECDSA sobre retodel servidor) | spike 0.2b/0.4: login OK en 1.5.6 local y 1.4.22 real |
| 0005 | tolerar comandos s2c desconocidos | `vendor_compat`: la línea cruda parsea exactamente a `ParseError::UnknownCommand` | spike: cada conexión recibe `notifybroadcastvideo` sin cortarse |
| 0006 | redactar `token=` en logs | no testable desde bed-conn (fn privada, sin tracing-subscriber) | logs de Fase 0 revisados a mano |
| 0007 | código de error TeaSpeak 3857 | `vendor_compat`: parsea la línea cruda `error id=3857` | task 0.3: re-uso de privilege key |
| 0008 | comandos crudos entrantes (opt-in) | `vendor_compat`: superficie API `ConnectOptions` | spike 0.4: veredictos desde la línea `error` cruda |
| 0009 | `extra_msg` en `Error::ConnectTs` | `vendor_compat`: fixture 521 conserva `extra_message` | spike 0.4/K: rechazo por límite de clones/IP |
| 0010 | código de error TeaSpeak 530 | `vendor_compat`: parsea la línea cruda `error id=530` | task 1.3: rechazo del handshake por joins rápidos desde una IP |

---

## 0001-add-tsdeclarations-data.patch

**Propósito:** añadir los 8 ficheros de datos del submódulo `tsdeclarations`
que el tarball no trae, para que el fork compile.

**Qué cambia:** crea `utils/tsproto-structs/declarations/{Book.toml,
BookToMessages.toml, Enums.toml, Errors.csv, Messages.toml, MessagesToBook.toml,
Permissions.csv, Versions.csv}`. Los incluye `include_str!` el build script de
`tsproto-structs` para generar los structs de mensajes/errores/permisos.

**Por qué:** los tarballs fuente de GitHub NO incluyen el contenido de
submódulos. Sin estos ficheros el árbol vendido no compila. El contenido es el
submódulo `tsdeclarations` tal y como estaba fijado por ese commit exacto:
`https://github.com/ReSpeak/tsdeclarations@83cb8a94b65021bb8ec4beb339e5bfbdd93df60f`
(MIT OR Apache-2.0, misma licencia dual de tsclientlib; verificado para D22 y
`deny.toml`, ver `NOTICE`).

**Riesgo de mantenimiento:** al mover el commit fijado hay que re-capturar estos
8 ficheros en la revisión del submódulo que use el NUEVO commit (no sirven los
viejos: el codegen puede esperar campos/estructuras distintas). Verificar
siempre con `cargo check` completo tras regenerar. Es el único parche que
mete "datos", no código: un diff ruidoso (≈370 KB) es normal.

## 0002-support-pre-3-1-ecdh-handshake.patch

**Propósito:** reintroducir el handshake pre-3.1 del protocolo TS3
(`initivexpand`, protocolo "viejo") que upstream eliminó en la rework de tsproto
de 2020.

**Qué cambia:**

- `tsproto/src/algorithms.rs`: nuevo enum `SharedIv { ProtocolOrig([u8; 20]),
  Protocol31([u8; 64]) }` y `compute_iv_mac_orig()`: ECDH con la clave de
  **identidad** del cliente (no una efímera), IV de 20 bytes con SHA-1, y
  derivación de clave por paquete que hashea solo los primeros **26** bytes
  (pre-3.1) en vez de 70 (3.1).
- `tsproto/src/client.rs`: aceptar `initivexpand` además de `initivexpand2`
  (alpha/beta/omega, sin `ot` obligatorio, sin licencia, sin `root`, sin
  paquete `clientek`), con validación de beta de 10 bytes y del eco de alpha.
- `tsproto/src/connection.rs`: `ConnectedParams::shared_iv` pasa a `SharedIv`.
- `tsproto/src/packet_codec.rs`: `initivexpand*` sigue ackeando el Init4; el
  ack de `initserver` ackea el `clientinit` con id 1 en pre-3.1 (id 2 en 3.1,
  donde `clientek` ocupa el primer id de comando).

**Por qué:** TeaSpeak con `experimental_31: 0` (el valor por defecto, tanto en
la 1.4.22 real como en la 1.5.6 local) responde `clientinitiv` con el comando
VIEJO `initivexpand`; upstream falla con `Expected initivexpand2 but got
Ok("initivexpand")`. Portado del upstream pre-rework
`ReSpeak/tsclientlib@7ead0cac` (MIT OR Apache-2.0).

**Prueba offline:** no hay: requiere red UDP, cripto de identidad y el reto del
servidor. Cubierto en vivo por el spike 0.2/0.4 (60 s conectado +
reconexiones, modos ts3 y teaspeak, en 1.5.6 local y 1.4.22 real;
`docs/phase0-report.md` §2).

**Riesgo de mantenimiento:** el más delicado del fork (cripto y re-envío).
Si upstream toca `algorithms.rs`, `connection.rs` o `packet_codec.rs`, hay que
re-portar con cuidado y re-validar EN VIVO (spike `ts3`). El IV con SHA-1 y la
derivación de 26 bytes son características del protocolo del cable, no
decisiones nuestras. El heuristic del ack de `initserver` (id 1 vs 2) depende
del orden de envío: si cambia el resender, revisarlo.

## 0003-add-teaspeak-client-flag.patch

**Propósito:** identificarse como cliente TeaSpeak con el flag `-teaspeak`
(argumento sin valor) dentro de `clientinitiv`.

**Qué cambia:**

- `utils/tsproto-packets/src/packets.rs`: `OutC2SInit4::new()` gana el parámetro
  `teaspeak: bool` y añade ` -teaspeak` al final del comando.
- `tsclientlib/src/lib.rs`: `ConnectOptions::teaspeak_client(bool)` +
  `get_teaspeak_client()` (default `false`).
- `tsproto/src/client.rs`: `Client::set_teaspeak_client()`; parseo de
  `teaspeak=1` en `initivexpand`/`initivexpand2` y log `info!` de confirmación.

**Por qué:** TeaSpeak reconoce a sus clientes por ese flag (confirmado por el
autor de TeaSpeak en ReSpeak/tsclientlib issue #12); el servidor contesta
`teaspeak=1` y trata la conexión como TeaClient. Es la base del modo por
defecto `teaspeak` (fase 0, `docs/mode-comparison.md`).

**Prueba offline:** `crates/bed-conn/tests/vendor_compat.rs`:
`out_c2s_init4_appends_teaspeak_flag` (formato byte-exacto del cable) y
`connect_options_expose_fork_flags` (superficie API). Evidencia en vivo:
spike 0.2b recibe `teaspeak=1` en ambos servidores.

**Riesgo de mantenimiento:** `OutC2SInit4::new()` cambia de firma: al
actualizar upstream, los call-sites nuevos del init fallarán a compilar hasta
re-portar (bien: el compilador nos protege). Si TeaSpeak endurece la detección
de clientes (riesgo 2 del informe de fase 0), la versión/plataforma son
configurables por perfil (D4) pero ESTE flag debe mantenerse.

## 0004-add-teaspeak-login-handshake.patch

**Propósito:** handshake de login de TeaSpeak (`handshakebegin` → reto →
`handshakeindentityproof`) antes de `clientinit`.

**Qué cambia:** `tsproto/src/client.rs`: método `teaspeak_login()` (solo si
`teaspeak_client`):

1. envía `handshakebegin intention=0 authentication_method=1 publicKey=<tomcrypt b64>`
   (1 = identidad TeamSpeak 3 en el enum de autenticación de TeaSpeak);
2. espera `handshakeidentityproof message=<reto> digest=SHA-256`;
3. responde `handshakeindentityproof proof=<firma ECDSA P-256/SHA-256 DER b64>`
   con la clave de identidad.

Nuevos errores `InvalidHandshakeIdentityProof` y
`UnsupportedHandshakeDigest`.

**Por qué:** identificado con `-teaspeak`, TeaSpeak rechaza el `clientinit`
directo con `error id=518 msg=not\slogged\sin`. El nombre `handshakeindentityproof`
conserva a propósito la grafía con la errata del servidor ("indentity");
`authentication_method` y nombres verificados contra el binario TeaSpeak 1.5.6
y contra TeaWeb **solo lectura** para hechos de protocolo, sin copiar código ni
texto (D22).

**Prueba offline:** no hay: el reto lo firma el flujo de red completo.
Cubierto en vivo por el spike 0.2b/0.4 (modo teaspeak OK en 1.5.6 local y
1.4.22 real).

**Riesgo de mantenimiento:** solo se soporta `digest=SHA-256` (el defecto del
servidor); si TeaSpeak añade métodos/parámetros de autenticación, extender
aquí. NO "corregir" la errata del nombre del comando: es la del servidor. Si
upstream reescribe `client.rs`, este método debe re-anclarse tras el paso de
init (antes de `clientinit`).

## 0005-tolerate-unknown-s2c-commands.patch

**Propósito:** que las notificaciones s2c que el TS3 no conoce se logueen a
`debug` en vez de `warn`.

**Qué cambia:** `tsclientlib/src/lib.rs`: cuando `InMessage::new` falla con
`ParseError::UnknownCommand(_)`, se loguea con `debug!("Ignoring unknown
command")`; el resto de errores de parseo sigue en `warn!`. En ambos casos la
conexión NO muere (upstream ya devolvía `None`; el parche solo baja el nivel).

**Por qué:** TeaSpeak envía en cada conexión notificaciones que TeamSpeak 3 no
declara (música, playlists, vídeo: p. ej. `notifybroadcastvideo`). Son
esperadas e inofensivas y no deben ensuciar los logs ni sugerir un fallo.

**Prueba offline:** `vendor_compat`:
`unknown_s2c_command_yields_unknown_command` verifica que la línea cruda
`notifybroadcastvideo …` parsea exactamente al variant
`ParseError::UnknownCommand` que este parche degrada. Que la conexión sigue
viva tras recibirla está probado EN VIVO en Fase 0 (todas las conexiones del
spike la recibieron).

**Riesgo de mantenimiento:** bajo. Si upstream reordena la ruta de parseo
(`handle_in_command`), re-anclar el `matches!(error, ParseError::UnknownCommand(_))`.

## 0006-redact-token-values-in-command-logging.patch

**Propósito:** redactar los valores `token=` en el log de comandos/paquetes
(seguridad D7: las privilege keys jamás en logs).

**Qué cambia:** `tsproto/src/log.rs`: nueva función privada `redact_command()`
que reescribe todo `token=<valor>` como `token=<redacted>`; aplicada en
`log_command` (formas string) y `log_packet` (forma `Debug` del paquete, que
cita el contenido entre `"`; los valores TS3-escapados nunca contienen espacio
ni `|` literales, así que el split es exacto). Se cubre IN y OUT.

**Por qué:** `privilegekeyuse token=<secreto>` (y `token=` en `tokenlist`,
`privilegekeydelete`, …) se escribiría textual en los logs de `tracing` cuando
`ConnectOptions::log_commands`/`log_packets` están activos.

**Hueco conocido (documentado a propósito):** el hex dump de
`ConnectOptions::log_udp_packets` NO se redacta. **bed-conn nunca debe activar
`log_udp_packets` en conexiones que porten tokens.** Tampoco se redactan los
eventos `StreamItem::RawCommand` del parche 0008 (por diseño: los consume
bed-conn, que es responsable de redactar antes de persistir).

**Prueba offline:** no testable desde bed-conn: la función es privada dentro
del fork y capturar `tracing` exigiría una dependencia extra. Verificado en
Fase 0 revisando a mano los logs del spike con `log_commands` activo. Si algún
día se necesita regresión, añadir `#[cfg(test)]` dentro del propio parche.

**Riesgo de mantenimiento:** bajo. Si upstream cambia el formato del log
(spans/campos), revisar que `redact_command` sigue aplicándose a AMBAS formas
(string y `Debug`).

## 0007-add-teaspeak-error-codes.patch

**Propósito:** añadir códigos de error de TeaSpeak desconocidos para las
declaraciones TS3.

**Qué cambia:** `utils/tsproto-structs/declarations/Errors.csv`: nueva fila
`token_use_limit_reached,token has reached its use limit,0x0f11` (= 3857).

**Por qué:** re-enviar `privilegekeyuse` con una key ya consumida responde
`error id=3857 msg=token\shas\sreached\sits\suse\slimit` (evidencia task 0.3,
`.data/phase0/enrollment.json`). Sin la fila, `Error::from_u32(3857)` falla y
`ts_bookkeeping` NO puede parsear el comando `error` completo: tsclientlib lo
descarta, el `MessageResult` del return_code pendiente nunca llega y el
llamador ve un timeout silencioso en vez de la respuesta real. 0x0F11 está
libre en TS3 (salta de 0x0F00 `privilege_key_invalid` a 0x1000 `voip_*`).

**IMPORTANTE:** el CSV no soporta comentarios (el build script parsea cada
línea como registro con `csv::Reader` y un comentario la rompe): solo filas de
datos. Nuevos códigos de TeaSpeak se añaden como filas nuevas, con evidencia
capturada del cable (mismo patrón).

**Prueba offline:** `vendor_compat`:
`error_3857_token_use_limit_parses_after_patch_0007` parsea la línea
byte-fiel del cable (la fixture `error_3857_token_use_limit.txt` de la tarea
0.4 quedó capturada por error con `error id=0`; ver comentario en el test) y
`unknown_error_id_breaks_parse_documenting_gap` documenta que un id
desconocido (0x0F01) sigue rompiendo el parseo tipado (el fallback es la
línea cruda del parche 0008).

**Riesgo de mantenimiento:** bajo (append-only). Al re-capturar
tsdeclarations para un commit nuevo (parche 0001), NO perder las filas
añadidas aquí: reaplicarlas sobre el CSV nuevo.

## 0008-expose-raw-incoming-commands.patch

**Propósito:** exponer el contenido crudo de cada comando entrante
(`StreamItem::RawCommand`, opt-in) y conservar el `msg=` del rechazo de
conexión en `Error::ConnectTs`.

**Qué cambia:**

- `tsclientlib/src/lib.rs`: `StreamItem::RawCommand(String)`;
  `ConnectOptions::raw_command_events(bool)` + getter (default `false`); en la
  ruta de recepción, si está activado, se emite el contenido crudo ANTES de
  parsear (y antes del evento parseado del mismo paquete);
  `Error::ConnectTs { id, message }` conserva el `msg=`.
- `tsclientlib/src/sync.rs`: el wrapper síncrono descarta `RawCommand`
  (solo tiene sentido para consumidores async).

**Por qué:** TeaSpeak responde cosas que las declaraciones TS3 no pueden
parsear, y tsclientlib las descarta silenciosamente (el parche 0005 solo evita
el warn): `notifypermissionlist` llega en muchas partes y las que solo traen
`permname`/`permdesc` les falta el `group_id_end` requerido (task 0.4);
`notifyclientinfo` trae valores que el parser rechaza (task 0.3); respuestas
planas como `cid=16` (channelcreate) o `version …` no tienen declaración
alguna. El bot necesita los bytes exactos para construir veredictos desde la
línea `error` cruda — el error tipado pierde `msg` — y para las fixtures de
Fase 1/2 (`docs/phase0-report.md` §5.4).

**No redacta:** el contenido del evento es byte-fiel; quien lo persista debe
redactar tokens/UIDs/IPs antes (la redacción del parche 0006 solo aplica al
log de `tracing`).

**Prueba offline:** `vendor_compat`: `connect_options_expose_fork_flags`
(superficie API). La emisión real de eventos está probada EN VIVO (spike 0.4:
los caps y las fixtures crudas se capturaron con este camino activo).

**Riesgo de mantenimiento:** la garantía de orden (RawCommand antes que el
evento parseado del mismo paquete) es load-bearing para bed-conn: al
re-portar, conservarla. El cambio de forma de `Error::ConnectTs` (struct
variant) obliga a revisar los `match` de callers al actualizar.

## 0009-connect-ts-extra-message.patch

**Propósito:** conservar el `extra_msg=` de los rechazos de conexión en
`Error::ConnectTs`.

**Qué cambia:** `tsclientlib/src/lib.rs`: el variant pasa a
`Error::ConnectTs { id, message, extra_message }`; en la traducción del error
tipado se copia `extra_message`.

**Por qué:** TeaSpeak 1.6/1.5 identifica el cheque exacto que falló en
`extra_msg`; p. ej. 521 responde
`error id=521 msg=too\smany\sclones\salready\sconnected
extra_msg=too\smany\sclones\sconnected\s(ip)`: el sufijo `(ip)` es la única
forma de distinguir el cheque de clones por IP del de hwid/uid (evidencia
task 0.4/K, `docs/capabilities.md` familia K; las probes necesitan backoff
distinto según el cheque).

**Prueba offline:** `vendor_compat`:
`error_521_keeps_extra_msg_after_patch_0009` parsea la fixture
`crates/bed-conn/tests/fixtures/error_521_too_many_clones.txt` y verifica que
el parseo tipado conserva `extra_message`. Que `Error::ConnectTs` lo acarrea
hasta el caller está probado EN VIVO (spike 0.4/K contra los dos servidores).

**Riesgo de mantenimiento:** `unwrap_or_default()` convierte la ausencia de
`extra_msg` en cadena vacía: bed-conn debe tratar vacío = "sin extra_msg". Si
upstream cambia el variant de nuevo, actualizar junto con 0008.

## 0010-add-teaspeak-error-530.patch

**Propósito:** añadir el código de error de TeaSpeak para el límite de intentos
de join por IP (`client_join_rate_limit_reached`), desconocido para las
declaraciones TS3.

**Qué cambia:** `utils/tsproto-structs/declarations/Errors.csv`: nueva fila
`client_join_rate_limit_reached,client has reached his join attempt
limit,0x0212` (= 530).

**Por qué:** el fixture local de TeaSpeak 1.5.6 (task 1.3, evidencia EN VIVO)
rechaza handshakes sucesivos rápidos desde una misma IP respondiendo al init
`error id=530 msg=client\shas\sreached\shis\sjoin\sattempt\slimit` (nombre y
mensaje verificados contra la tabla de errores del propio binario del
servidor). Sin la fila, `Error::from_u32(530)` falla y el comando `error` no
se puede parsear tipado: el rechazo real del handshake se enmascara como
`ConnectFailed [InitserverTimeout]` (5 s de timeout), lo que confunde la
lógica de reintento de bed-conn — el servidor contestó DEPROPÓSITAMENTE con
un rate limit y hay que esperar la ventana, no reintentar en seco ni caer al
fallback de modo. 0x0212 está libre en TS3 (la familia `client_*` del CSV
termina en 0x0210 `client_not_subscribed` y salta a 0x0300 `channel_*`). El
id aparece en reconexiones rápidas sucesivas desde una IP: relevante para el
backoff entre intentos (el helper `connect_guest_retry` de los tests live ya
pausa por esto).

**Prueba offline:** `vendor_compat`:
`error_530_client_join_rate_limit_parses_after_patch_0010` parsea la línea
byte-fiel del cable y verifica el error tipado `ClientJoinRateLimitReached`
con el mensaje des-escapado y sin `return_code` (es un rechazo de handshake,
igual que el 521 del parche 0009). La aparición real del id está probada EN
VIVO en task 1.3 (`crates/bed-conn/tests/connection_live.rs`, encabezado "El
rechazo id=530 del fixture").

**Riesgo de mantenimiento:** bajo (append-only, mismo patrón que 0007). Al
re-capturar tsdeclarations para un commit nuevo (parche 0001), NO perder las
filas añadidas aquí ni en 0007: reaplicarlas sobre el CSV nuevo. Si TeaSpeak
introduce más códigos propios, añadirlos como filas nuevas con evidencia
capturada del cable (ver el IMPORTANTE del parche 0007: el CSV no soporta
comentarios).
