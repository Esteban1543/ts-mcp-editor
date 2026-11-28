# Informe de decisión — FASE 0 (tarea 0.5)

**Fecha:** 2026-11-26 · **Veredicto: GO** (pendiente de aprobación del usuario)
**Alcance probado:** conexión como cliente UDP (sin ServerQuery), enrolamiento con privilege key, matriz de comandos de administración, permisos exclusivos de TeaSpeak, antiflood y límite de conexiones por IP.

## 1. Servidores

| | Local (fixture Docker) | Real |
|---|---|---|
| Versión | TeaSpeak 1.5.6 [Build 1622030009] | TeaSpeak **1.4.22-beta** [Build 1601831390] (hosting comercial) |
| Dirección | `teaspeak:9987` (red compose) | 203.0.113.10:5050 |
| Estado | desechable (`scripts/ts-reset.sh`) | identidad EDITOR enrolada como **Server Admin (sgid 6068)**, cldbid redactado |

El skew de versiones es real y confirmado: el catálogo de permisos **debe** construirse desde el `permissionlist` en vivo de cada servidor (decisión D6), porque los conjuntos difieren (359 local vs 358 real) y los `permid` cambian (p. ej. `b_group_is_permanent` 162→167).

## 2. Resultados clave

| Prueba | Resultado |
|---|---|
| Conexión como cliente UDP, modo TS3 | OK en ambos servidores (requiere el handshake pre-3.1, parche 0002) |
| Conexión modo TeaSpeak (`-teaspeak` + login `handshakebegin`→`handshakeindentityproof`) | OK en ambos; el servidor responde `teaspeak=1`. **Modo elegido por defecto** |
| Enrolamiento con privilege key (`privilegekeyuse`) | OK; grupo persiste tras reconectar (local sgid 9, real sgid 6068). Reúso de key → `error id=3857` |
| Matriz de capacidades (13 familias) | Todo OK salvo `channellist`/`serverinfo`/`hostinfo` como comandos de cliente (id 256): los canales se leen del burst/Book |
| Permisos exclusivos de TeaSpeak (música, playlists, vídeo, query…) | **Legibles y escribibles en ambos modos y en ambos servidores** (criterio GO). Matiz: `b_video_screen` NO existe en el real 1.4.22 |
| Lote de permisos | 10 permisos en un solo comando OK (bool/int mezclados) |
| Tokens | `privilegekeyadd` OK (sintaxis TS3); `tokenadd` devuelve 1538 pero crea el token → usar siempre `privilegekeyadd` |
| Antiflood | Server Admin lo **ignora** (96 cmd/s, 749 comandos, 0 errores). El limiter de 4 cmd/s del producto es diseño propio |
| Límite por IP / clones | Rechazo con `error id=521` + `extra_msg` (ventana ~11–31 s por co-IP); hwid por sesión obligatorio; probes necesitarán backoff |
| Errores de permisos (guest) | `error id=2568` con `failed_permid` (formato capturado para FakeServer) |

## 3. Comparación de modos (resumen)

- `permissionlist`: mismos conjuntos tras normalizar la grafía (43 nombres llevan U+0332 insertado en modo ts3 — normalizar siempre antes de comparar).
- El modo TeaSpeak aporta: `client_type_exact=5`, campos extra en `channellist`, y compatibilidad con servidores que solo aceptan TeaClient. El modo ts3 queda como respaldo configurable.

## 4. Fork de tsclientlib (9 parches, `vendor/patches/`)

0001 datos de tsdeclarations (sin ellos no compila) · 0002 handshake pre-3.1 ECDH · 0003 flag `-teaspeak` · 0004 login TeaSpeak (ECDSA P-256) · 0005 tolerar comandos s2c desconocidos · 0006 redactar `token=` en logs · 0007 códigos de error TeaSpeak · 0008 exponer comandos entrantes crudos · 0009 conservar `extra_msg` en rechazos. `cargo xtask vendor` es idempotente y el árbol regenerado es byte-idéntico.

## 5. Decisiones que arrastra la Fase 1

1. Modo por defecto `teaspeak`; `auto|teaspeak|ts3` por perfil.
2. Catálogo de permisos: fuente = `permissionlist` en vivo (el propio manda); test de regresión de exclusivos con `b_client_music_create_temporary` (existe en ambas versiones), no con `b_video_screen`.
3. Conexión: esperar burst pesado de conexión (`notifypermissionlist` de 77 KB llega dentro del burst en 1.4.22) y reordenación de paquetes en WAN (recuperable).
4. Actor de conexión: hwid único por sesión; `return_code` pierde el `msg` del error (solo id) → el veredicto canónico se construye desde la línea `error` cruda; respuestas multiparte: una parte `error` por cada parte del comando.
5. `servergroupsbyclientid` como guest devuelve 1281 (usar Book como fallback); vacío = 1281 en general.
6. Creación de canales: el `cid` llega en `notifychannelcreated`; resolver ids por diff + prefijo, no confiar en args ambiguos.
7. `servergroupadd type=1` auto-añade `b_group_is_permanent`; `channeledit` con valor inválido → 1283; propiedades desconocidas se ignoran.
8. Recomendación: añadir en Fase 2 un **segundo fixture local con TeaSpeak 1.4.22** (el repo lo publica) para correr la suite live contra las dos versiones que existen en la realidad (la del usuario real y la 1.5.6). Coste bajo, valor alto.

## 6. Artefactos

- `docs/capabilities.md` (matriz completa), `docs/mode-comparison.md` (local + sección servidor real).
- `data/live/permissionlist_{1.5.6,1.4.22-beta-1601831390}_{teaspeak,ts3}.json`.
- `crates/bed-conn/tests/fixtures/` (44 fixtures crudas redactadas).
- `./.data/phase0/`: `identity.txt` (admin local), `real_identity.txt` (admin real = futuro EDITOR), `enrollment.json`, `real_enrollment.json`, `caps_*.json`.
- Spike `phase0-spike` con modos: `ts3|teaspeak|enroll|caps|real-enroll|real-caps`.

## 7. Riesgos vigentes (actualizados)

1. Versiones de TeaSpeak dispersas en compradores → el catálogo en vivo y `capabilities.md` como fuente; nada hardcoded.
2. Detección de cliente TeaSpeak podría endurecerse en futuras versiones del servidor → versión/plataforma configurables por perfil sin recompilar.
3. Sin git: backups manuales en `./.backups/` al cierre de cada tarea (en vigor).
