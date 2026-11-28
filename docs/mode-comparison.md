# Comparación de modos de cliente — TeaSpeak 1.5.6 (tarea 0.4)

Pregunta que decide el GO de 0.5: **¿el modo `ts3` ve o escribe menos permisos que el modo `teaspeak`?**

## `permissionlist` por modo

| modo | permisos | notify-permissionlist | límites group_id_end |
|---|---|---|---|
| teaspeak | 359 | 1 | 26 |
| ts3 | 359 | 1 | 26 |

### Permisos presentes en un modo y no en el otro

(comparación con nombres normalizados: TeaSpeak 1.5.6 mapea los nombres por tipo de cliente y en modo `ts3` devuelve 43 de ellos con un carácter invisible U+0332 insertado; la escritura con el nombre limpio funciona igual — ver la sección de grafía)

**Ninguno**: los conjuntos son idénticos (mismo servidor, mismo `permissionlist`; el modo de cliente no cambia el catálogo, solo la grafía de 43 nombres).

### Nombres que difieren en la GRAFÍA entre modos (43 de 359 en `ts3`)

En `ts3` llegan con un U+0332 (COMBINING LOW LINE) insertado e idénticos (limpios) en `teaspeak` — fuente: `permission_mapping.txt` del server (resources/permission_mapping.txt, grupo 0=TS3). Fase 1/2 debe normalizar (quitar U+0332) antes de comparar o indexar:

- `b_virtualserver_modify_default_musicgroup`
- `b_virtualserver_modify_music_bot_limit`
- `i_max_playlist_size`
- `i_max_playlists`
- `i_client_max_clones_hwid`
- `b_client_enforce_valid_hwid`
- `b_client_music_create_permanent`
- `b_client_music_create_semi_permanent`
- `b_client_music_create_temporary`
- `b_client_music_modify_permanent`
- `b_client_music_modify_semi_permanent`
- `b_client_music_modify_temporary`
- `i_client_music_create_modify_max_volume`
- `i_client_music_limit`
- `i_client_music_needed_delete_power`
- `i_client_music_delete_power`
- `i_client_music_play_power`
- `i_client_music_needed_play_power`
- `i_client_music_modify_power`
- `i_client_music_needed_modify_power`
- `i_client_music_rename_power`
- `i_client_music_needed_rename_power`
- `b_virtualserver_playlist_permission_list`
- `b_playlist_create`
- `i_playlist_view_power`
- `i_playlist_needed_view_power`
- `i_playlist_modify_power`
- `i_playlist_needed_modify_power`
- `i_playlist_permission_modify_power`
- `i_playlist_needed_permission_modify_power`
- `i_playlist_delete_power`
- `i_playlist_needed_delete_power`
- `i_playlist_song_add_power`
- `i_playlist_song_needed_add_power`
- `i_playlist_song_remove_power`
- `i_playlist_song_needed_remove_power`
- `i_playlist_song_move_power`
- `i_playlist_song_needed_move_power`
- `b_client_music_channel_list`
- `b_client_music_server_list`
- `i_client_music_info`
- `i_client_music_needed_info`
- `b_client_ban_hwid`

## Permisos exclusivos de TeaSpeak: ¿legibles y escribibles por modo? (matriz H)

| permiso | escribir (addperm) | leer (-permsid) | borrar | modo |
|---|---|---|---|---|
| b_client_music_create_temporary | OK | OK | OK | teaspeak |
| b_playlist_create | OK | OK | OK | teaspeak |
| b_video_screen | OK | OK | OK | teaspeak |
| i_client_max_channels | OK | OK | OK | teaspeak |
| b_client_query_create | OK | OK | OK | teaspeak |
| b_client_music_create_temporary | OK | OK | OK | ts3 |
| b_playlist_create | OK | OK | OK | ts3 |
| b_video_screen | OK | OK | OK | ts3 |
| i_client_max_channels | OK | OK | OK | ts3 |
| b_client_query_create | OK | OK | OK | ts3 |

## Otras diferencias de comportamiento observadas

### modo `teaspeak`

- `client_type_exact` en notifycliententerview: **true**
- campos extra de TeaSpeak en `channellist`: channel_last_left, channel_created_at, channel_created_by, channel_conversation_history_length, channel_conversation_mode, channel_sidebar_mode
- respuesta `notifyclientinfo` a `clientinfo`: **true**
- `channellistentries` visto: **false**

### modo `ts3`

- `client_type_exact` en notifycliententerview: **false**
- campos extra de TeaSpeak en `channellist`: ninguno
- respuesta `notifyclientinfo` a `clientinfo`: **true**
- `channellistentries` visto: **false**

## Conclusión

El catálogo de permisos es **idéntico en ambos modos** (359 permisos): el modo de cliente NO cambia lo que `permissionlist` devuelve. Las diferencias son de FORMATO de notificaciones (ver arriba), no de capacidades.

## Servidor real

Tarea 0.4R: capturas en vivo del servidor REAL del usuario (perfil `principal`, coordenadas en `.env`; la privilege key se consumió UNA vez en 0.3R y no aparece aquí). Evidencia estructurada: `./.data/phase0/real_caps.json` y `./.data/phase0/real_enrollment.json`.

- Servidor real: **TeaSpeak 1.4.22-beta [Build: 1601831390]** · modo ganador del enrolamiento: **teaspeak**
- Capturas: `data/live/permissionlist_1.4.22-beta-1601831390_teaspeak.json` y `data/live/permissionlist_1.4.22-beta-1601831390_ts3.json`

### `permissionlist`: real vs local 1.5.6

| servidor | modo | permisos | notify-permissionlist | límites group_id_end |
|---|---|---|---|---|
| real | teaspeak | 358 | 1 | 26 |
| real | ts3 | 358 | 1 | 26 |
| local 1.5.6 | teaspeak | 359 | 1 | 26 |
| local 1.5.6 | ts3 | 359 | 1 | 26 |

### Diferencias de conjuntos (nombres normalizados U+0332)

- real (teaspeak) vs local (teaspeak): **10 solo en el real, 11 solo en el local**
  - solo real: `b_virtualserver_select_godmode`
  - solo real: `b_virtualserver_token_list`
  - solo real: `b_virtualserver_token_add`
  - solo real: `b_virtualserver_token_delete`
  - solo real: `b_virtualserver_modify_weblist`
  - solo real: `b_channel_create_private`
  - solo real: `b_channel_create_modify_with_codec_speex8`
  - solo real: `b_channel_create_modify_with_codec_speex16`
  - solo real: `b_channel_create_modify_with_codec_speex32`
  - solo real: `b_channel_create_modify_with_codec_celtmono48`
  - solo local: `b_virtualserver_token_list_all`
  - solo local: `i_virtualserver_token_limit`
  - solo local: `b_virtualserver_token_edit_all`
  - solo local: `b_virtualserver_token_delete_all`
  - solo local: `b_channel_create_modify_sidebar_mode`
  - solo local: `b_video_screen`
  - solo local: `b_video_camera`
  - solo local: `i_video_max_kbps`
  - solo local: `i_video_max_streams`
  - solo local: `i_video_max_screen_streams`
  - solo local: `i_video_max_camera_streams`
- real (ts3) vs local (ts3): **10 solo en el real, 11 solo en el local**
  - solo real: `b_virtualserver_select_godmode`
  - solo real: `b_virtualserver_token_list`
  - solo real: `b_virtualserver_token_add`
  - solo real: `b_virtualserver_token_delete`
  - solo real: `b_virtualserver_modify_weblist`
  - solo real: `b_channel_create_private`
  - solo real: `b_channel_create_modify_with_codec_speex8`
  - solo real: `b_channel_create_modify_with_codec_speex16`
  - solo real: `b_channel_create_modify_with_codec_speex32`
  - solo real: `b_channel_create_modify_with_codec_celtmono48`
  - solo local: `b_virtualserver_token_list_all`
  - solo local: `i_virtualserver_token_limit`
  - solo local: `b_virtualserver_token_edit_all`
  - solo local: `b_virtualserver_token_delete_all`
  - solo local: `b_channel_create_modify_sidebar_mode`
  - solo local: `b_video_screen`
  - solo local: `b_video_camera`
  - solo local: `i_video_max_kbps`
  - solo local: `i_video_max_streams`
  - solo local: `i_video_max_screen_streams`
  - solo local: `i_video_max_camera_streams`
- grafía entre modos del real: **43** nombres de `ts3` difieren crudos de `teaspeak` (en el local son 43, por el U+0332 de `permission_mapping.txt`)
  - `b_virtualserver_modify_default_musicgroup → b_virtualserver_modify_default_̲musicgroup`
  - `b_virtualserver_modify_music_bot_limit → b_virtualserver_modify_̲music_bot_limit`
  - `i_max_playlist_size → i_max_̲playlist_size`
  - `i_max_playlists → i_max_̲playlists`
  - `i_client_max_clones_hwid → i_client_max_clones_̲hwid`
- permisos exclusivos de TeaSpeak presentes en el real: 4 de 5 (b_client_music_create_temporary, b_playlist_create, i_client_max_channels, b_client_query_create)

### Escrituras del smoke `[mcp-test]` (0.4R, guard activo)

| paso | veredicto |
|---|---|
| servergroupadd [mcp-test] R-grp | OK |
| servergroupaddperm LOTE (4 permisos, 1 comando) | OK |
| servergrouppermlist -permsid (read-back) | OK |
| servergroupdelperm LOTE (4 permisos) | OK |
| servergroupdel (force=1) | OK |
| channelcreate [mcp-test] R-chan | OK |
| channelcreate [mcp-test] R-sub | OK |
| channelmove (R-sub bajo R-chan) | OK |
| channeladdperm i_channel_needed_join_power=10 | OK |
| channelpermlist -permsid (read-back) | OK |
| channeldelperm | OK |
| channeldelete R-sub (hijo primero, force=1) | OK |
| channeldelete R-chan (padre, force=1) | OK |

**servergrouppermlist -permsid (read-back)**:

```text
notifyservergrouppermlist sgid=6074 permsid=b_channel_create_temporary permvalue=1 permnegated=0 permskip=0|permsid=i_channel_modify_power permvalue=50 permnegated=0 permskip=0|permsid=b_group_is_permanent permvalue=1 permnegated=0 permskip=0|permsid=b_client_music_create_temporary permvalue=1 permnegated=0 permskip=0|permsid=b_playlist_create permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=4
```

**channelpermlist -permsid (read-back)**:

```text
notifychannelpermlist cid=5 permsid=i_channel_needed_modify_power permvalue=75 permnegated=0 permskip=0|permsid=i_channel_needed_delete_power permvalue=75 permnegated=0 permskip=0|permsid=i_channel_needed_join_power permvalue=10 permnegated=0 permskip=0
error id=0 msg=ok return_code=14
```

### Limpieza y enrolamiento

- `channellist (Book/burst fresco)` → **0** entidades `[mcp-test]` restantes
- `servergrouplist` → **0** entidades `[mcp-test]` restantes
- `channelgrouplist` → **0** entidades `[mcp-test]` restantes
- entidades `[mcp-test]` borradas en el barrido: 0
- reconexión final: grupo **Server Admin** (sgid 6068) presente → el enrolamiento sigue vivo

### Notas de 0.4R para Fase 1

- permid presente en el permissionlist real (modo teaspeak): **true**
- permid presente en el permissionlist real (modo ts3): **true**
- smoke: 13 comandos, 0 fallos; limpieza final: cero [mcp-test]

