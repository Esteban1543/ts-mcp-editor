# Matriz de capacidades — TeaSpeak 1.5.6 local (tarea 0.4)

Servidor: **TeaSpeak 1.5.6 [Build: 1622030009]** · fixture Docker local (teaspeak:9987). Fuente de evidencia: `./.data/phase0/caps_<modo>.json` (comandos y respuestas crudas, REDACTADOS: token/UID/IP).

Modos ejecutados: **teaspeak** (esta ejecución) y **ts3** (caps_ts3.json).

Disciplina: toda entidad creada lleva el prefijo `[mcp-test]`; el runner rechaza en código (guard) cualquier escritura fuera de regla; al final se verificó con listados frescos que quedaban **0** entidades `[mcp-test]`.

## Veredicto por familia

| Familia | teaspeak | ts3 |
|---|---|---|
| F. DB clients | 8 OK | 8 OK |
| D. Permission discovery | 14 OK | 14 OK |
| A. Channels | 26 OK · 0 ERROR · 1 UNSUP | 26 OK · 0 ERROR · 1 UNSUP |
| B. Server groups | 18 OK | 18 OK |
| C. Client perms | 4 OK · 1 ERROR · 0 UNSUP | 4 OK · 1 ERROR · 0 UNSUP |
| E. Tokens | 12 OK · 2 ERROR · 0 UNSUP | 12 OK · 2 ERROR · 0 UNSUP |
| L. Subscriptions | 6 OK | 6 OK |
| G. serveredit | 2 OK | 2 OK |
| H. TeaSpeak-exclusive perms | 8 OK | 8 OK |
| I. Negative tests (guest) | 9 OK · 5 ERROR · 0 UNSUP | 7 OK · 5 ERROR · 0 UNSUP |
| M. Extra evidence | 4 OK | 4 OK |
| Cleanup | 7 OK | 11 OK |
| J. Antiflood | 3 OK · 0 ERROR · 1 UNSUP | — |
| K. IP limit | 3 OK · 5 ERROR · 0 UNSUP | — |

## Detalle por familia y comando

### F. DB clients

#### throwaway conectado (antes que el admin)

**teaspeak** → `OK`

- nota: cldbid=34: conectó sin rechazo siendo la primera conexión de la IP; el admin entró después (límite de clones: ver K2)
**ts3** → `OK`

- nota: cldbid=28: conectó sin rechazo siendo la primera conexión de la IP; el admin entró después (límite de clones: ver K2)

### D. Permission discovery

#### permissionlist (completo)

**teaspeak** → `OK`

```text
permissionlist
```

```text
notifycliententerview cfid=0 reasonid=2 ctid=4 client_unique_identifier=REDACTED client_nickname=Im\sa\smusic\sbot! client_version=TeaMusic client_platform=internal client_input_muted=0 client_output_muted=0 client_outputonly_muted=0 client_input_hardware=1 client_output_hardware=1 client_meta_data client_is_recording=0 client_database_id=3 clid=1 client_channel_group_id=14 client_servergroups=11 client_totalconnections=0 client_away=0 client_away_message client_type=0 client_type_exact=4 client…(+1529 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelsubscribed es=0 cid=4
notifyclientneededpermissions permid=24 permvalue=1|permid=29 permvalue=1|permid=36 permvalue=1|permid=39 permvalue=1|permid=40 permvalue=1|permid=41 permvalue=1|permid=49 permvalue=1|permid=50 permvalue=1|permid=52 permvalue=1|permid=53 permvalue=1|permid=54 permvalue=1|permid=55 permvalue=1|permid=56 permvalue=1|permid=57 permvalue=1|permid=58 permvalue=1|permid=59 permvalue=1|permid=60 permvalue=1|permid=61 permvalue=1|permid=62 permvalue=1|permid=63 permvalue=1|permid=64 permvalue=1|permid=6…(+3764 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+479 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelgrouplist cgid=6 type=0 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50|cgid=7 type=0 name=Operator sortid=0 savedb=1 namemode=0 iconid=200 n_modifyp=75 n_member_addp=30 n_member_removep=30|cgid=8 type=0 name=Guest sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=75 n_member_addp=0 n_member_removep=0|cgid=12 type=1 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50…(+231 chars truncados para el doc; línea completa en caps_<modo>.json)
notifypermissionlist group_id_end=0|group_id_end=7|group_id_end=13|group_id_end=18|group_id_end=21|group_id_end=21|group_id_end=33|group_id_end=48|group_id_end=81|group_id_end=86|group_id_end=88|group_id_end=111|group_id_end=132|group_id_end=139|group_id_end=156|group_id_end=166|group_id_end=172|group_id_end=174|group_id_end=198|group_id_end=200|group_id_end=261|group_id_end=274|group_id_end=302|group_id_end=316|group_id_end=341|group_id_end=359|permname=b_serverinstance_help_view permdesc=Retri…(+35267 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=0
```

- nota: mensaje parseado: notifyclientneededpermissions

- nota: mensaje parseado: notifypermissionlist
**ts3** → `OK`

```text
permissionlist
```

```text
notifypermissionlist group_id_end=0|group_id_end=7|group_id_end=13|group_id_end=18|group_id_end=21|group_id_end=21|group_id_end=33|group_id_end=48|group_id_end=81|group_id_end=86|group_id_end=88|group_id_end=111|group_id_end=132|group_id_end=139|group_id_end=156|group_id_end=166|group_id_end=172|group_id_end=174|group_id_end=198|group_id_end=200|group_id_end=261|group_id_end=274|group_id_end=302|group_id_end=316|group_id_end=341|group_id_end=359|permname=b_serverinstance_help_view permdesc=Retri…(+35310 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=0
```

- nota: mensaje parseado: notifypermissionlist

#### formato de permissionlist

**teaspeak** → `OK`

- nota: 1 comandos notifypermissionlist separados, 359 entradas, 26 límites group_id_end; permid presente: true
**ts3** → `OK`

- nota: 1 comandos notifypermissionlist separados, 359 entradas, 26 límites group_id_end; permid presente: true

### A. Channels

#### channellist (listado explícito)

**teaspeak** → `UNSUPPORTED`

```text
channellist
```

```text
error id=256 msg=command\snot\sfound return_code=1
```
**ts3** → `UNSUPPORTED`

```text
channellist
```

```text
error id=256 msg=command\snot\sfound return_code=1
```

#### channelcreate (padre, con propiedades)

**teaspeak** → `OK`

```text
channelcreate cpid=0 channel_name=[mcp-test]\sroot channel_topic=[mcp-test]\sroot\stopic channel_codec=4 channel_codec_quality=8 channel_maxclients=24 channel_flag_permanent=1
```

```text
notifychannelcreated cid=6 cpid=0 channel_name=[mcp-test]\sroot channel_topic=[mcp-test]\sroot\stopic channel_codec=4 channel_codec_quality=8 channel_maxclients=24 channel_maxfamilyclients=-1 channel_order=5 channel_flag_permanent=1 channel_flag_semi_permanent=0 channel_flag_default=0 channel_flag_password=0 channel_codec_latency_factor=1 channel_codec_is_unencrypted=1 channel_delete_delay=60 channel_flag_maxclients_unlimited=0 channel_flag_maxfamilyclients_unlimited=1 channel_flag_maxfamilyclie…(+376 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=3
```
**ts3** → `OK`

```text
channelcreate cpid=0 channel_name=[mcp-test]\sroot channel_topic=[mcp-test]\sroot\stopic channel_codec=4 channel_codec_quality=8 channel_maxclients=24 channel_flag_permanent=1
```

```text
notifychannelcreated cid=6 cpid=0 channel_name=[mcp-test]\sroot channel_topic=[mcp-test]\sroot\stopic channel_codec=4 channel_codec_quality=8 channel_maxclients=24 channel_maxfamilyclients=-1 channel_order=5 channel_flag_permanent=1 channel_flag_semi_permanent=0 channel_flag_default=0 channel_flag_password=0 channel_codec_latency_factor=1 channel_codec_is_unencrypted=1 channel_delete_delay=60 channel_flag_maxclients_unlimited=0 channel_flag_maxfamilyclients_unlimited=1 channel_flag_maxfamilyclie…(+198 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=3
```

#### channelcreate → cid

**teaspeak** → `OK`

- nota: cid resuelto: 6
**ts3** → `OK`

- nota: cid resuelto: 6

#### channelcreate (sub, cpid=0)

**teaspeak** → `OK`

```text
channelcreate cpid=0 channel_name=[mcp-test]\ssub channel_topic=[mcp-test]\ssub\stopic channel_flag_permanent=1
```

```text
notifychannelcreated cid=7 cpid=0 channel_name=[mcp-test]\ssub channel_topic=[mcp-test]\ssub\stopic channel_codec=4 channel_codec_quality=7 channel_maxclients=-1 channel_maxfamilyclients=-1 channel_order=6 channel_flag_permanent=1 channel_flag_semi_permanent=0 channel_flag_default=0 channel_flag_password=0 channel_codec_latency_factor=1 channel_codec_is_unencrypted=1 channel_delete_delay=60 channel_flag_maxclients_unlimited=1 channel_flag_maxfamilyclients_unlimited=1 channel_flag_maxfamilyclient…(+374 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=5
```
**ts3** → `OK`

```text
channelcreate cpid=0 channel_name=[mcp-test]\ssub channel_topic=[mcp-test]\ssub\stopic channel_flag_permanent=1
```

```text
notifychannelcreated cid=7 cpid=0 channel_name=[mcp-test]\ssub channel_topic=[mcp-test]\ssub\stopic channel_codec=4 channel_codec_quality=7 channel_maxclients=-1 channel_maxfamilyclients=-1 channel_order=6 channel_flag_permanent=1 channel_flag_semi_permanent=0 channel_flag_default=0 channel_flag_password=0 channel_codec_latency_factor=1 channel_codec_is_unencrypted=1 channel_delete_delay=60 channel_flag_maxclients_unlimited=1 channel_flag_maxfamilyclients_unlimited=1 channel_flag_maxfamilyclient…(+196 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=5
```

#### channeledit (topic)

**teaspeak** → `OK`

```text
channeledit cid=6 channel_topic=[mcp-test]\stopic\seditado
```

```text
notifychanneledited channel_topic=[mcp-test]\stopic\seditado cid=6 reasonid=10 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED
error id=0 msg=ok return_code=7
```
**ts3** → `OK`

```text
channeledit cid=6 channel_topic=[mcp-test]\stopic\seditado
```

```text
notifychanneledited channel_topic=[mcp-test]\stopic\seditado cid=6 reasonid=10 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED
error id=0 msg=ok return_code=7
```

#### channelmove (sub → bajo el padre)

**teaspeak** → `OK`

```text
channelmove cid=7 cpid=6
```

```text
notifychannelmoved invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonid=1 cid=7 cpid=6 order=0
error id=0 msg=ok return_code=8
```
**ts3** → `OK`

```text
channelmove cid=7 cpid=6
```

```text
notifychannelmoved invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonid=1 cid=7 cpid=6 order=0
error id=0 msg=ok return_code=8
```

#### channeladdperm (permsid)

**teaspeak** → `OK`

```text
channeladdperm cid=6 permsid=i_channel_needed_join_power permvalue=10
```

```text
error id=0 msg=ok return_code=9
```
**ts3** → `OK`

```text
channeladdperm cid=6 permsid=i_channel_needed_join_power permvalue=10
```

```text
error id=0 msg=ok return_code=9
```

#### channelpermlist (sin -permsid)

**teaspeak** → `OK`

```text
channelpermlist cid=6
```

```text
notifychannelpermlist cid=6 permid=130 permvalue=75 permnegated=0 permskip=0|permid=139 permvalue=75 permnegated=0 permskip=0|permid=146 permvalue=10 permnegated=0 permskip=0
error id=0 msg=ok return_code=10
```

- nota: mensaje parseado: notifychannelpermlist
**ts3** → `OK`

```text
channelpermlist cid=6
```

```text
notifychannelpermlist cid=6 permid=130 permvalue=75 permnegated=0 permskip=0|permid=139 permvalue=75 permnegated=0 permskip=0|permid=146 permvalue=10 permnegated=0 permskip=0
error id=0 msg=ok return_code=10
```

- nota: mensaje parseado: notifychannelpermlist

#### channelpermlist -permsid

**teaspeak** → `OK`

```text
channelpermlist cid=6 -permsid
```

```text
notifychannelpermlist cid=6 permsid=i_channel_needed_modify_power permvalue=75 permnegated=0 permskip=0|permsid=i_channel_needed_delete_power permvalue=75 permnegated=0 permskip=0|permsid=i_channel_needed_join_power permvalue=10 permnegated=0 permskip=0
error id=0 msg=ok return_code=11
```
**ts3** → `OK`

```text
channelpermlist cid=6 -permsid
```

```text
notifychannelpermlist cid=6 permsid=i_channel_needed_modify_power permvalue=75 permnegated=0 permskip=0|permsid=i_channel_needed_delete_power permvalue=75 permnegated=0 permskip=0|permsid=i_channel_needed_join_power permvalue=10 permnegated=0 permskip=0
error id=0 msg=ok return_code=11
```

#### channelpermlist formato

**teaspeak** → `OK`

- nota: sin -permsid usa permid=true; con -permsid usa permsid=true
**ts3** → `OK`

- nota: sin -permsid usa permid=true; con -permsid usa permsid=true

#### channeldelperm (permsid)

**teaspeak** → `OK`

```text
channeldelperm cid=6 permsid=i_channel_needed_join_power
```

```text
error id=0 msg=ok return_code=12
```
**ts3** → `OK`

```text
channeldelperm cid=6 permsid=i_channel_needed_join_power
```

```text
error id=0 msg=ok return_code=12
```

#### channelgrouplist (listado explícito)

**teaspeak** → `OK`

```text
channelgrouplist
```

```text
notifychannelgrouplist cgid=6 type=0 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50|cgid=7 type=0 name=Operator sortid=0 savedb=1 namemode=0 iconid=200 n_modifyp=75 n_member_addp=30 n_member_removep=30|cgid=8 type=0 name=Guest sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=75 n_member_addp=0 n_member_removep=0|cgid=12 type=1 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50…(+231 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=13
```
**ts3** → `OK`

```text
channelgrouplist
```

```text
notifychannelgrouplist cgid=6 type=0 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50|cgid=7 type=0 name=Operator sortid=0 savedb=1 namemode=0 iconid=200 n_modifyp=75 n_member_addp=30 n_member_removep=30|cgid=8 type=0 name=Guest sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=75 n_member_addp=0 n_member_removep=0|cgid=12 type=1 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50…(+231 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=13
```

#### channelgroupadd

**teaspeak** → `OK`

```text
channelgroupadd name=[mcp-test]\scgrp type=1
```

```text
notifychannelgroupadded cgid=42
error id=0 msg=ok return_code=15
```
**ts3** → `OK`

```text
channelgroupadd name=[mcp-test]\scgrp type=1
```

```text
notifychannelgroupadded cgid=36
error id=0 msg=ok return_code=15
```

#### channelgroupaddperm

**teaspeak** → `OK`

```text
channelgroupaddperm cgid=42 permsid=i_channel_needed_join_power permvalue=10
```

```text
error id=0 msg=ok return_code=17
```
**ts3** → `OK`

```text
channelgroupaddperm cgid=36 permsid=i_channel_needed_join_power permvalue=10
```

```text
error id=0 msg=ok return_code=17
```

#### channelgrouppermlist (sin -permsid)

**teaspeak** → `OK`

```text
channelgrouppermlist cgid=42
```

```text
notifychannelgrouppermlist cgid=42 permid=146 permvalue=10 permnegated=0 permskip=0|permid=162 permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=18
```

- nota: mensaje parseado: notifychannelgrouppermlist
**ts3** → `OK`

```text
channelgrouppermlist cgid=36
```

```text
notifychannelgrouppermlist cgid=36 permid=146 permvalue=10 permnegated=0 permskip=0|permid=162 permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=18
```

- nota: mensaje parseado: notifychannelgrouppermlist

#### channelgrouppermlist -permsid

**teaspeak** → `OK`

```text
channelgrouppermlist cgid=42 -permsid
```

```text
notifychannelgrouppermlist cgid=42 permsid=i_channel_needed_join_power permvalue=10 permnegated=0 permskip=0|permsid=b_group_is_permanent permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=19
```

- nota: mensaje parseado: notifychannelgrouppermlist
**ts3** → `OK`

```text
channelgrouppermlist cgid=36 -permsid
```

```text
notifychannelgrouppermlist cgid=36 permsid=i_channel_needed_join_power permvalue=10 permnegated=0 permskip=0|permsid=b_group_is_permanent permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=19
```

- nota: mensaje parseado: notifychannelgrouppermlist

#### channelgrouprename

**teaspeak** → `OK`

```text
channelgrouprename cgid=42 name=[mcp-test]\scgrp\srenamed
```

```text
error id=0 msg=ok return_code=20
```
**ts3** → `OK`

```text
channelgrouprename cgid=36 name=[mcp-test]\scgrp\srenamed
```

```text
error id=0 msg=ok return_code=20
```

#### channelgroupdelperm

**teaspeak** → `OK`

```text
channelgroupdelperm cgid=42 permsid=i_channel_needed_join_power
```

```text
notifychannelgrouplist cgid=6 type=0 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50|cgid=7 type=0 name=Operator sortid=0 savedb=1 namemode=0 iconid=200 n_modifyp=75 n_member_addp=30 n_member_removep=30|cgid=8 type=0 name=Guest sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=75 n_member_addp=0 n_member_removep=0|cgid=12 type=1 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50…(+362 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=21
```
**ts3** → `OK`

```text
channelgroupdelperm cgid=36 permsid=i_channel_needed_join_power
```

```text
notifychannelgrouplist cgid=6 type=0 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50|cgid=7 type=0 name=Operator sortid=0 savedb=1 namemode=0 iconid=200 n_modifyp=75 n_member_addp=30 n_member_removep=30|cgid=8 type=0 name=Guest sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=75 n_member_addp=0 n_member_removep=0|cgid=12 type=1 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50…(+362 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=21
```

#### setclientchannelgroup (propio)

**teaspeak** → `OK`

```text
setclientchannelgroup cgid=42 cid=6 cldbid=4
```

```text
error id=0 msg=ok return_code=22
```
**ts3** → `OK`

```text
setclientchannelgroup cgid=36 cid=6 cldbid=4
```

```text
error id=0 msg=ok return_code=22
```

#### channelclientaddperm

**teaspeak** → `OK`

```text
channelclientaddperm cid=6 cldbid=4 permsid=i_channel_needed_join_power permvalue=10
```

```text
error id=0 msg=ok return_code=23
```
**ts3** → `OK`

```text
channelclientaddperm cid=6 cldbid=4 permsid=i_channel_needed_join_power permvalue=10
```

```text
error id=0 msg=ok return_code=23
```

#### channelclientpermlist (sin -permsid)

**teaspeak** → `OK`

```text
channelclientpermlist cid=6 cldbid=4
```

```text
notifychannelclientpermlist cid=6 cldbid=4 permid=146 permvalue=10 permnegated=0 permskip=0
error id=0 msg=ok return_code=24
```

- nota: mensaje parseado: notifychannelclientpermlist
**ts3** → `OK`

```text
channelclientpermlist cid=6 cldbid=4
```

```text
notifychannelclientpermlist cid=6 cldbid=4 permid=146 permvalue=10 permnegated=0 permskip=0
error id=0 msg=ok return_code=24
```

- nota: mensaje parseado: notifychannelclientpermlist

#### channelclientpermlist -permsid

**teaspeak** → `OK`

```text
channelclientpermlist cid=6 cldbid=4 -permsid
```

```text
notifychannelclientpermlist cid=6 cldbid=4 permsid=i_channel_needed_join_power permvalue=10 permnegated=0 permskip=0
error id=0 msg=ok return_code=25
```

- nota: mensaje parseado: notifychannelclientpermlist
**ts3** → `OK`

```text
channelclientpermlist cid=6 cldbid=4 -permsid
```

```text
notifychannelclientpermlist cid=6 cldbid=4 permsid=i_channel_needed_join_power permvalue=10 permnegated=0 permskip=0
error id=0 msg=ok return_code=25
```

- nota: mensaje parseado: notifychannelclientpermlist

#### channelclientdelperm

**teaspeak** → `OK`

```text
channelclientdelperm cid=6 cldbid=4 permsid=i_channel_needed_join_power
```

```text
error id=0 msg=ok return_code=26
```
**ts3** → `OK`

```text
channelclientdelperm cid=6 cldbid=4 permsid=i_channel_needed_join_power
```

```text
error id=0 msg=ok return_code=26
```

#### channeldelete (hijo, force=1)

**teaspeak** → `OK`

```text
channeldelete cid=7 force=1
```

```text
notifychanneldeleted cid=7 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonid=10
error id=0 msg=ok return_code=27
```
**ts3** → `OK`

```text
channeldelete cid=7 force=1
```

```text
notifychanneldeleted cid=7 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonid=10
error id=0 msg=ok return_code=27
```

### B. Server groups

#### servergrouplist (listado explícito)

**teaspeak** → `OK`

```text
servergrouplist
```

```text
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+479 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=28
```
**ts3** → `OK`

```text
servergrouplist
```

```text
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+479 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=28
```

#### servergroupadd

**teaspeak** → `OK`

```text
servergroupadd name=[mcp-test]\sgrp type=1
```

```text
notifyservergroupadded sgid=43
error id=0 msg=ok return_code=30
```
**ts3** → `OK`

```text
servergroupadd name=[mcp-test]\sgrp type=1
```

```text
notifyservergroupadded sgid=37
error id=0 msg=ok return_code=30
```

#### servergroupadd → sgid

**teaspeak** → `OK`

- nota: sgid resuelto: 43
**ts3** → `OK`

- nota: sgid resuelto: 37

#### servergrouprename

**teaspeak** → `OK`

```text
servergrouprename sgid=43 name=[mcp-test]\sgrp\srenamed
```

```text
error id=0 msg=ok return_code=32
```
**ts3** → `OK`

```text
servergrouprename sgid=37 name=[mcp-test]\sgrp\srenamed
```

```text
error id=0 msg=ok return_code=32
```

#### servergrouppermlist (baseline, sin -permsid)

**teaspeak** → `OK`

```text
servergrouppermlist sgid=43
```

```text
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+609 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyservergrouppermlist sgid=43 permid=162 permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=33
```

- nota: mensaje parseado: notifyservergrouppermlist
**ts3** → `OK`

```text
servergrouppermlist sgid=37
```

```text
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+609 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyservergrouppermlist sgid=37 permid=162 permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=33
```

- nota: mensaje parseado: notifyservergrouppermlist

#### servergroupaddperm LOTE (10 permisos, 1 comando)

**teaspeak** → `OK`

```text
servergroupaddperm sgid=43 permsid=b_client_music_create_temporary permvalue=1 permnegated=0 permskip=0|permsid=b_playlist_create permvalue=1 permnegated=0 permskip=0|permsid=b_video_screen permvalue=1 permnegated=0 permskip=0|permsid=i_client_max_channels permvalue=10 permnegated=0 permskip=0|permsid=b_client_query_create permvalue=1 permnegated=0 permskip=0|permsid=b_channel_create_temporary permvalue=1 permnegated=0 permskip=0|permsid=b_channel_create_permanent permvalue=1 permnegated=0 permskip=0|permsid=i_channel_needed_join_power permvalue=10 permnegated=0 permskip=0|permsid=i_client_talk_power permvalue=25 permnegated=0 permskip=0|permsid=b_client_is_priority_speaker permvalue=1 permnegated=0 permskip=0
```

```text
error id=0 msg=ok return_code=34|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok
```
**ts3** → `OK`

```text
servergroupaddperm sgid=37 permsid=b_client_music_create_temporary permvalue=1 permnegated=0 permskip=0|permsid=b_playlist_create permvalue=1 permnegated=0 permskip=0|permsid=b_video_screen permvalue=1 permnegated=0 permskip=0|permsid=i_client_max_channels permvalue=10 permnegated=0 permskip=0|permsid=b_client_query_create permvalue=1 permnegated=0 permskip=0|permsid=b_channel_create_temporary permvalue=1 permnegated=0 permskip=0|permsid=b_channel_create_permanent permvalue=1 permnegated=0 permskip=0|permsid=i_channel_needed_join_power permvalue=10 permnegated=0 permskip=0|permsid=i_client_talk_power permvalue=25 permnegated=0 permskip=0|permsid=b_client_is_priority_speaker permvalue=1 permnegated=0 permskip=0
```

```text
error id=0 msg=ok return_code=34|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok
```

#### servergrouppermlist (tras lote, sin -permsid)

**teaspeak** → `OK`

```text
servergrouppermlist sgid=43
```

```text
notifyservergrouppermlist sgid=43 permid=90 permvalue=1 permnegated=0 permskip=0|permid=92 permvalue=1 permnegated=0 permskip=0|permid=146 permvalue=10 permnegated=0 permskip=0|permid=162 permvalue=1 permnegated=0 permskip=0|permid=209 permvalue=10 permnegated=0 permskip=0|permid=214 permvalue=1 permnegated=0 permskip=0|permid=232 permvalue=1 permnegated=0 permskip=0|permid=247 permvalue=1 permnegated=0 permskip=0|permid=309 permvalue=25 permnegated=0 permskip=0|permid=317 permvalue=1 permnegated=0 permskip=0|permid=331 permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=35
```

- nota: mensaje parseado: notifyservergrouppermlist
**ts3** → `OK`

```text
servergrouppermlist sgid=37
```

```text
notifyservergrouppermlist sgid=37 permid=90 permvalue=1 permnegated=0 permskip=0|permid=92 permvalue=1 permnegated=0 permskip=0|permid=146 permvalue=10 permnegated=0 permskip=0|permid=162 permvalue=1 permnegated=0 permskip=0|permid=209 permvalue=10 permnegated=0 permskip=0|permid=214 permvalue=1 permnegated=0 permskip=0|permid=232 permvalue=1 permnegated=0 permskip=0|permid=247 permvalue=1 permnegated=0 permskip=0|permid=309 permvalue=25 permnegated=0 permskip=0|permid=317 permvalue=1 permnegated=0 permskip=0|permid=331 permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=35
```

- nota: mensaje parseado: notifyservergrouppermlist

#### servergrouppermlist -permsid (tras lote)

**teaspeak** → `OK`

```text
servergrouppermlist sgid=43 -permsid
```

```text
notifyservergrouppermlist sgid=43 permsid=b_channel_create_permanent permvalue=1 permnegated=0 permskip=0|permsid=b_channel_create_temporary permvalue=1 permnegated=0 permskip=0|permsid=i_channel_needed_join_power permvalue=10 permnegated=0 permskip=0|permsid=b_group_is_permanent permvalue=1 permnegated=0 permskip=0|permsid=i_client_max_channels permvalue=10 permnegated=0 permskip=0|permsid=b_client_is_priority_speaker permvalue=1 permnegated=0 permskip=0|permsid=b_client_music_create_temporary …(+292 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=36
```

- nota: mensaje parseado: notifyservergrouppermlist
**ts3** → `OK`

```text
servergrouppermlist sgid=37 -permsid
```

```text
notifyservergrouppermlist sgid=37 permsid=b_channel_create_permanent permvalue=1 permnegated=0 permskip=0|permsid=b_channel_create_temporary permvalue=1 permnegated=0 permskip=0|permsid=i_channel_needed_join_power permvalue=10 permnegated=0 permskip=0|permsid=b_group_is_permanent permvalue=1 permnegated=0 permskip=0|permsid=i_client_max_channels permvalue=10 permnegated=0 permskip=0|permsid=b_client_is_priority_speaker permvalue=1 permnegated=0 permskip=0|permsid=b_client_̲music_create_temporary…(+294 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=36
```

- nota: mensaje parseado: notifyservergrouppermlist

#### lectura del lote

**teaspeak** → `OK`

- nota: permlist permid=11 entradas; -permsid=11 entradas (10 esperadas)
**ts3** → `OK`

- nota: permlist permid=11 entradas; -permsid=11 entradas (10 esperadas)

#### servergroupdelperm LOTE (5 normales, parts)

**teaspeak** → `OK`

```text
servergroupdelperm sgid=43 permsid=b_channel_create_temporary|permsid=b_channel_create_permanent|permsid=i_channel_needed_join_power|permsid=i_client_talk_power|permsid=b_client_is_priority_speaker
```

```text
error id=0 msg=ok return_code=37|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok
```
**ts3** → `OK`

```text
servergroupdelperm sgid=37 permsid=b_channel_create_temporary|permsid=b_channel_create_permanent|permsid=i_channel_needed_join_power|permsid=i_client_talk_power|permsid=b_client_is_priority_speaker
```

```text
error id=0 msg=ok return_code=37|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok
```

#### servergroupaddclient (propio)

**teaspeak** → `OK`

```text
servergroupaddclient sgid=43 cldbid=4
```

```text
notifyclientupdated clid=3 client_servergroups=9,43
notifyservergroupclientadded invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED sgid=43 clid=3 name=[mcp-test]\scaps-admin cluid=REDACTED
error id=0 msg=ok return_code=38
```
**ts3** → `OK`

```text
servergroupaddclient sgid=37 cldbid=4
```

```text
notifyclientupdated clid=3 client_servergroups=9,37
notifyservergroupclientadded invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED sgid=37 clid=3 name=[mcp-test]\scaps-admin cluid=REDACTED
error id=0 msg=ok return_code=38
```

#### servergroupsbyclientid (verifica pertenencia)

**teaspeak** → `OK`

```text
servergroupsbyclientid cldbid=4
```

```text
notifyservergroupsbyclientid name=Server\sAdmin sgid=9 cldbid=4|name=[mcp-test]\sgrp\srenamed sgid=43 cldbid=4
error id=0 msg=ok return_code=39
```

- nota: mensaje parseado: notifyservergroupsbyclientid
**ts3** → `OK`

```text
servergroupsbyclientid cldbid=4
```

```text
notifyservergroupsbyclientid name=Server\sAdmin sgid=9 cldbid=4|name=[mcp-test]\sgrp\srenamed sgid=37 cldbid=4
error id=0 msg=ok return_code=39
```

- nota: mensaje parseado: notifyservergroupsbyclientid

#### pertenencia

**teaspeak** → `OK`

- nota: servergroupsbyclientid muestra el grupo: true
**ts3** → `OK`

- nota: servergroupsbyclientid muestra el grupo: true

#### servergroupdelclient (propio)

**teaspeak** → `OK`

```text
servergroupdelclient sgid=43 cldbid=4
```

```text
notifyclientupdated clid=3 client_servergroups=9
notifyservergroupclientdeleted invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED sgid=43 clid=3 name=[mcp-test]\scaps-admin cluid=REDACTED
error id=0 msg=ok return_code=40
```
**ts3** → `OK`

```text
servergroupdelclient sgid=37 cldbid=4
```

```text
notifyclientupdated clid=3 client_servergroups=9
notifyservergroupclientdeleted invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED sgid=37 clid=3 name=[mcp-test]\scaps-admin cluid=REDACTED
error id=0 msg=ok return_code=40
```

#### servergroupcopy (solo [mcp-test])

**teaspeak** → `OK`

```text
servergroupcopy ssgid=43 tsgid=0 name=[mcp-test]\sgrp\scopy type=1
```

```text
notifyservergroupcopied sgid=44
error id=0 msg=ok return_code=42
```
**ts3** → `OK`

```text
servergroupcopy ssgid=37 tsgid=0 name=[mcp-test]\sgrp\scopy type=1
```

```text
notifyservergroupcopied sgid=38
error id=0 msg=ok return_code=42
```

#### servergroupdelete (copia, force=1)

**teaspeak** → `OK`

```text
servergroupdel sgid=44 force=1
```

```text
error id=0 msg=ok return_code=44
```
**ts3** → `OK`

```text
servergroupdel sgid=38 force=1
```

```text
error id=0 msg=ok return_code=44
```

#### borrado del original

**teaspeak** → `OK`

- nota: el grupo 43 original se borra en H (B-final)
**ts3** → `OK`

- nota: el grupo 37 original se borra en H (B-final)

### C. Client perms

#### clientpermlist (baseline, sin -permsid)

**teaspeak** → `ERROR(1281) msg="sql empty result set"`

```text
clientpermlist cldbid=4
```

```text
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+609 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=1281 msg=sql\sempty\sresult\sset return_code=45
```
**ts3** → `ERROR(1281) msg="sql empty result set"`

```text
clientpermlist cldbid=4
```

```text
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+609 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=1281 msg=sql\sempty\sresult\sset return_code=45
```

#### clientaddperm (propio, permsid)

**teaspeak** → `OK`

```text
clientaddperm cldbid=4 permsid=b_channel_create_temporary permvalue=1 permskip=0
```

```text
error id=0 msg=ok return_code=46
```
**ts3** → `OK`

```text
clientaddperm cldbid=4 permsid=b_channel_create_temporary permvalue=1 permskip=0
```

```text
error id=0 msg=ok return_code=46
```

#### clientpermlist (sin -permsid)

**teaspeak** → `OK`

```text
clientpermlist cldbid=4
```

```text
notifyclientpermlist cldbid=4 permid=92 permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=47
```

- nota: mensaje parseado: notifyclientpermlist
**ts3** → `OK`

```text
clientpermlist cldbid=4
```

```text
notifyclientpermlist cldbid=4 permid=92 permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=47
```

- nota: mensaje parseado: notifyclientpermlist

#### clientpermlist -permsid

**teaspeak** → `OK`

```text
clientpermlist cldbid=4 -permsid
```

```text
notifyclientpermlist cldbid=4 permsid=b_channel_create_temporary permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=48
```

- nota: mensaje parseado: notifyclientpermlist
**ts3** → `OK`

```text
clientpermlist cldbid=4 -permsid
```

```text
notifyclientpermlist cldbid=4 permsid=b_channel_create_temporary permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=48
```

- nota: mensaje parseado: notifyclientpermlist

#### clientdelperm (propio, permsid)

**teaspeak** → `OK`

```text
clientdelperm cldbid=4 permsid=b_channel_create_temporary
```

```text
error id=0 msg=ok return_code=49
```
**ts3** → `OK`

```text
clientdelperm cldbid=4 permsid=b_channel_create_temporary
```

```text
error id=0 msg=ok return_code=49
```

### D. Permission discovery

#### permidgetbyname b_channel_create_temporary

**teaspeak** → `OK`

```text
permidgetbyname permsid=b_channel_create_temporary
```

```text
permid=92
error id=0 msg=ok return_code=50
```
**ts3** → `OK`

```text
permidgetbyname permsid=b_channel_create_temporary
```

```text
permid=92
error id=0 msg=ok return_code=50
```

#### permidgetbyname b_client_music_create_temporary

**teaspeak** → `OK`

```text
permidgetbyname permsid=b_client_music_create_temporary
```

```text
permid=232
error id=0 msg=ok return_code=51
```
**ts3** → `OK`

```text
permidgetbyname permsid=b_client_music_create_temporary
```

```text
permid=232
error id=0 msg=ok return_code=51
```

#### permidgetbyname b_virtualserver_channelgroup_create

**teaspeak** → `OK`

```text
permidgetbyname permsid=b_virtualserver_channelgroup_create
```

```text
permid=174
error id=0 msg=ok return_code=52
```
**ts3** → `OK`

```text
permidgetbyname permsid=b_virtualserver_channelgroup_create
```

```text
permid=174
error id=0 msg=ok return_code=52
```

#### permidgetbyname b_client_ignore_antiflood

**teaspeak** → `OK`

```text
permidgetbyname permsid=b_client_ignore_antiflood
```

```text
permid=219
error id=0 msg=ok return_code=53
```
**ts3** → `OK`

```text
permidgetbyname permsid=b_client_ignore_antiflood
```

```text
permid=219
error id=0 msg=ok return_code=53
```

#### permget (permsid)

**teaspeak** → `OK`

```text
permget permsid=b_channel_create_temporary
```

```text
permsid=b_channel_create_temporary permid=92 permvalue=1
error id=0 msg=ok return_code=54
```
**ts3** → `OK`

```text
permget permsid=b_channel_create_temporary
```

```text
permsid=b_channel_create_temporary permid=92 permvalue=1
error id=0 msg=ok return_code=54
```

#### permfind (permsid, asignado en B)

**teaspeak** → `OK`

```text
permfind permsid=b_channel_create_temporary
```

```text
notifypermfind t=0 p=92 v=1 id1=9 id2=0|t=0 p=92 v=1 id1=10 id2=0|t=0 p=92 v=1 id1=11 id2=0
error id=0 msg=ok return_code=55
```

- nota: mensaje parseado: notifypermfind
**ts3** → `OK`

```text
permfind permsid=b_channel_create_temporary
```

```text
notifypermfind t=0 p=92 v=1 id1=9 id2=0|t=0 p=92 v=1 id1=10 id2=0|t=0 p=92 v=1 id1=11 id2=0
error id=0 msg=ok return_code=55
```

- nota: mensaje parseado: notifypermfind

#### permoverview (permsid)

**teaspeak** → `OK`

```text
permoverview cid=6 cldbid=4 permsid=b_channel_create_temporary
```

```text
notifypermoverview cldbid=4 cid=6 return_code=56 t=0 id1=9 id2=0 p=22 v=1 n=0 s=0|t=0 id1=9 id2=0 p=32790 v=75 n=0 s=0|t=0 id1=9 id2=0 p=23 v=1 n=0 s=0|t=0 id1=9 id2=0 p=32791 v=75 n=0 s=0|t=0 id1=9 id2=0 p=24 v=1 n=0 s=0|t=0 id1=9 id2=0 p=32792 v=75 n=0 s=0|t=0 id1=9 id2=0 p=25 v=1 n=0 s=0|t=0 id1=9 id2=0 p=32793 v=75 n=0 s=0|t=0 id1=9 id2=0 p=26 v=1 n=0 s=0|t=0 id1=9 id2=0 p=32794 v=75 n=0 s=0|t=0 id1=9 id2=0 p=27 v=1 n=0 s=0|t=0 id1=9 id2=0 p=32795 v=75 n=0 s=0|t=0 id1=9 id2=0 p=28 v=1 n=0 s=…(+21200 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=56
```

- nota: mensaje parseado: notifypermoverview
**ts3** → `OK`

```text
permoverview cid=6 cldbid=4 permsid=b_channel_create_temporary
```

```text
notifypermoverview cldbid=4 cid=6 return_code=56 t=0 id1=9 id2=0 p=22 v=1 n=0 s=0|t=0 id1=9 id2=0 p=32790 v=75 n=0 s=0|t=0 id1=9 id2=0 p=23 v=1 n=0 s=0|t=0 id1=9 id2=0 p=32791 v=75 n=0 s=0|t=0 id1=9 id2=0 p=24 v=1 n=0 s=0|t=0 id1=9 id2=0 p=32792 v=75 n=0 s=0|t=0 id1=9 id2=0 p=25 v=1 n=0 s=0|t=0 id1=9 id2=0 p=32793 v=75 n=0 s=0|t=0 id1=9 id2=0 p=26 v=1 n=0 s=0|t=0 id1=9 id2=0 p=32794 v=75 n=0 s=0|t=0 id1=9 id2=0 p=27 v=1 n=0 s=0|t=0 id1=9 id2=0 p=32795 v=75 n=0 s=0|t=0 id1=9 id2=0 p=28 v=1 n=0 s=…(+21200 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=56
```

- nota: mensaje parseado: notifypermoverview

#### permget i_client_max_clones_uid (valor propio admin)

**teaspeak** → `OK`

```text
permget permsid=i_client_max_clones_uid
```

```text
permsid=i_client_max_clones_uid permid=203 permvalue=10
error id=0 msg=ok return_code=57
```
**ts3** → `OK`

```text
permget permsid=i_client_max_clones_uid
```

```text
permsid=i_client_max_clones_uid permid=203 permvalue=10
error id=0 msg=ok return_code=57
```

#### permget i_client_max_clones_ip (valor propio admin)

**teaspeak** → `OK`

```text
permget permsid=i_client_max_clones_ip
```

```text
permsid=i_client_max_clones_ip permid=204 permvalue=10
error id=0 msg=ok return_code=58
```
**ts3** → `OK`

```text
permget permsid=i_client_max_clones_ip
```

```text
permsid=i_client_max_clones_ip permid=204 permvalue=10
error id=0 msg=ok return_code=58
```

#### permget i_client_max_clones_hwid (valor propio admin)

**teaspeak** → `OK`

```text
permget permsid=i_client_max_clones_hwid
```

```text
permsid=i_client_max_clones_hwid permid=205 permvalue=10
error id=0 msg=ok return_code=59
```
**ts3** → `OK`

```text
permget permsid=i_client_max_clones_hwid
```

```text
permsid=i_client_max_clones_̲hwid permid=205 permvalue=10
error id=0 msg=ok return_code=59
```

#### permfind i_client_max_clones_ip (quién lo tiene)

**teaspeak** → `OK`

```text
permfind permsid=i_client_max_clones_ip
```

```text
notifypermfind t=0 p=204 v=10 id1=9 id2=0|t=0 p=204 v=2 id1=10 id2=0
error id=0 msg=ok return_code=60
```

- nota: mensaje parseado: notifypermfind
**ts3** → `OK`

```text
permfind permsid=i_client_max_clones_ip
```

```text
notifypermfind t=0 p=204 v=10 id1=9 id2=0|t=0 p=204 v=2 id1=10 id2=0
error id=0 msg=ok return_code=60
```

- nota: mensaje parseado: notifypermfind

#### permfind i_client_max_clones_hwid (quién lo tiene)

**teaspeak** → `OK`

```text
permfind permsid=i_client_max_clones_hwid
```

```text
notifypermfind t=0 p=205 v=10 id1=9 id2=0|t=0 p=205 v=2 id1=10 id2=0
error id=0 msg=ok return_code=61
```

- nota: mensaje parseado: notifypermfind
**ts3** → `OK`

```text
permfind permsid=i_client_max_clones_hwid
```

```text
notifypermfind t=0 p=205 v=10 id1=9 id2=0|t=0 p=205 v=2 id1=10 id2=0
error id=0 msg=ok return_code=61
```

- nota: mensaje parseado: notifypermfind

### E. Tokens

#### privilegekeyadd (sintaxis TS3: tokentype/tokenid1…)

**teaspeak** → `OK`

```text
privilegekeyadd tokentype=0 tokenid1=43 tokenid2=0 tokendescription=[mcp-test]\scap-token
```

```text
notifytokenadd action_id=22 token=REDACTED token_id=22
error id=0 msg=ok return_code=62
```

- nota: mensaje parseado: notifytokenadd
**ts3** → `OK`

```text
privilegekeyadd tokentype=0 tokenid1=37 tokenid2=0 tokendescription=[mcp-test]\scap-token
```

```text
notifytokenadd action_id=18 token=REDACTED token_id=18
error id=0 msg=ok return_code=62
```

- nota: mensaje parseado: notifytokenadd

#### tokenadd (sintaxis TeaSpeak: action_type/action_id1…)

**teaspeak** → `ERROR(1538) msg="invalid parameter"`

```text
tokenadd action_type=0 action_id1=43 action_id2=0 token_description=[mcp-test]\scap-token2
```

```text
notifytokenadd action_id=23 token=REDACTED token_id=23
error id=1538 msg=invalid\sparameter extra_msg=action_type return_code=63
```

- nota: mensaje parseado: notifytokenadd
**ts3** → `ERROR(1538) msg="invalid parameter"`

```text
tokenadd action_type=0 action_id1=37 action_id2=0 token_description=[mcp-test]\scap-token2
```

```text
notifytokenadd action_id=19 token=REDACTED token_id=19
error id=1538 msg=invalid\sparameter extra_msg=action_type return_code=63
```

- nota: mensaje parseado: notifytokenadd

#### sintaxis que funciona

**teaspeak** → `OK`

- nota: privilegekeyadd TS3: true; tokenadd TeaSpeak: false; tokens creados: 2
**ts3** → `OK`

- nota: privilegekeyadd TS3: true; tokenadd TeaSpeak: false; tokens creados: 2

#### tokenlist

**teaspeak** → `OK`

```text
tokenlist
```

```text
notifytokenlist token=REDACTED token_id=22 token_created=1795653107 token_expired=0 token_use_count=0 token_max_uses=0 token_issuer_database_id=4 token_description=[mcp-test]\scap-token token_type=0 token_id1=0 token_id2=0 token_count=2|token=REDACTED token_id=23 token_created=1795653107 token_expired=0 token_use_count=0 token_max_uses=0 token_issuer_database_id=4 token_description=[mcp-test]\scap-token2 token_type=0 token_id1=0 token_id2=0
error id=0 msg=ok return_code=64
```

- nota: mensaje parseado: notifytokenlist
**ts3** → `OK`

```text
tokenlist
```

```text
notifytokenlist token=REDACTED token_id=18 token_created=1795652621 token_expired=0 token_use_count=0 token_max_uses=0 token_issuer_database_id=4 token_description=[mcp-test]\scap-token token_type=0 token_id1=0 token_id2=0 token_count=2|token=REDACTED token_id=19 token_created=1795652621 token_expired=0 token_use_count=0 token_max_uses=0 token_issuer_database_id=4 token_description=[mcp-test]\scap-token2 token_type=0 token_id1=0 token_id2=0
error id=0 msg=ok return_code=64
```

- nota: mensaje parseado: notifytokenlist

#### privilegekeylist (alias)

**teaspeak** → `OK`

```text
privilegekeylist
```

```text
notifytokenlist token=REDACTED token_id=22 token_created=1795653107 token_expired=0 token_use_count=0 token_max_uses=0 token_issuer_database_id=4 token_description=[mcp-test]\scap-token token_type=0 token_id1=0 token_id2=0 token_count=2|token=REDACTED token_id=23 token_created=1795653107 token_expired=0 token_use_count=0 token_max_uses=0 token_issuer_database_id=4 token_description=[mcp-test]\scap-token2 token_type=0 token_id1=0 token_id2=0
error id=0 msg=ok return_code=65
```

- nota: mensaje parseado: notifytokenlist
**ts3** → `OK`

```text
privilegekeylist
```

```text
notifytokenlist token=REDACTED token_id=18 token_created=1795652621 token_expired=0 token_use_count=0 token_max_uses=0 token_issuer_database_id=4 token_description=[mcp-test]\scap-token token_type=0 token_id1=0 token_id2=0 token_count=2|token=REDACTED token_id=19 token_created=1795652621 token_expired=0 token_use_count=0 token_max_uses=0 token_issuer_database_id=4 token_description=[mcp-test]\scap-token2 token_type=0 token_id1=0 token_id2=0
error id=0 msg=ok return_code=65
```

- nota: mensaje parseado: notifytokenlist

#### tokenlist -new

**teaspeak** → `OK`

```text
tokenlist -new
```

```text
notifytokenlist token=REDACTED token_id=22 token_created=1795653107 token_expired=0 token_use_count=0 token_max_uses=0 token_issuer_database_id=4 token_description=[mcp-test]\scap-token token_count=2|token=REDACTED token_id=23 token_created=1795653107 token_expired=0 token_use_count=0 token_max_uses=0 token_issuer_database_id=4 token_description=[mcp-test]\scap-token2
error id=0 msg=ok return_code=66
```
**ts3** → `OK`

```text
tokenlist -new
```

```text
notifytokenlist token=REDACTED token_id=18 token_created=1795652621 token_expired=0 token_use_count=0 token_max_uses=0 token_issuer_database_id=4 token_description=[mcp-test]\scap-token token_count=2|token=REDACTED token_id=19 token_created=1795652621 token_expired=0 token_use_count=0 token_max_uses=0 token_issuer_database_id=4 token_description=[mcp-test]\scap-token2
error id=0 msg=ok return_code=66
```

#### listados

**teaspeak** → `OK`

- nota: tokenlist: true; privilegekeylist: true; tokenlist -new: true
**ts3** → `OK`

- nota: tokenlist: true; privilegekeylist: true; tokenlist -new: true

#### privilegekeyuse (consume la key, desde el desechable)

**teaspeak** → `OK`

```text
privilegekeyuse token=<redacted>
```

```text
notifycliententerview cfid=0 ctid=4 reasonid=0 invokerid=0 invokername=undefined invokeruid=REDACTED client_unique_identifier=REDACTED client_nickname=[mcp-test]\scaps-admin client_version=TeaClient\s1.5.6-2\samd64 client_platform=Linux client_input_muted=0 client_output_muted=0 client_outputonly_muted=0 client_input_hardware=1 client_output_hardware=1 client_meta_data client_is_recording=0 client_database_id=4 clid=3 client_channel_group_id=0 client_servergroups=0 client_totalconnections=92 cli…(+602 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyclientupdated clid=3 client_talk_power=75
notifyclientupdated clid=3 client_servergroups=9 client_channel_group_id=14
notifychannelcreated cid=6 cpid=0 channel_name=[mcp-test]\sroot channel_topic=[mcp-test]\sroot\stopic channel_codec=4 channel_codec_quality=8 channel_maxclients=24 channel_maxfamilyclients=-1 channel_order=4 channel_flag_permanent=1 channel_flag_semi_permanent=0 channel_flag_default=0 channel_flag_password=0 channel_codec_latency_factor=1 channel_codec_is_unencrypted=1 channel_delete_delay=60 channel_flag_maxclients_unlimited=0 channel_flag_maxfamilyclients_unlimited=1 channel_flag_maxfamilyclie…(+376 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelcreated cid=7 cpid=0 channel_name=[mcp-test]\ssub channel_topic=[mcp-test]\ssub\stopic channel_codec=4 channel_codec_quality=7 channel_maxclients=-1 channel_maxfamilyclients=-1 channel_order=6 channel_flag_permanent=1 channel_flag_semi_permanent=0 channel_flag_default=0 channel_flag_password=0 channel_codec_latency_factor=1 channel_codec_is_unencrypted=1 channel_delete_delay=60 channel_flag_maxclients_unlimited=1 channel_flag_maxfamilyclients_unlimited=1 channel_flag_maxfamilyclient…(+374 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychanneledited channel_topic=[mcp-test]\stopic\seditado cid=6 reasonid=10 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED
notifychannelmoved invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonid=1 cid=7 cpid=6 order=0
notifychannelgrouplist cgid=6 type=0 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50|cgid=7 type=0 name=Operator sortid=0 savedb=1 namemode=0 iconid=200 n_modifyp=75 n_member_addp=30 n_member_removep=30|cgid=8 type=0 name=Guest sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=75 n_member_addp=0 n_member_removep=0|cgid=12 type=1 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50…(+353 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelgrouplist cgid=6 type=0 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50|cgid=7 type=0 name=Operator sortid=0 savedb=1 namemode=0 iconid=200 n_modifyp=75 n_member_addp=30 n_member_removep=30|cgid=8 type=0 name=Guest sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=75 n_member_addp=0 n_member_removep=0|cgid=12 type=1 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50…(+362 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychanneldeleted cid=7 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonid=10
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+600 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+609 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyclientupdated clid=3 client_servergroups=9,43
notifyservergroupclientadded invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED sgid=43 clid=3 name=[mcp-test]\scaps-admin cluid=REDACTED
notifyclientupdated clid=3 client_servergroups=9
notifyservergroupclientdeleted invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED sgid=43 clid=3 name=[mcp-test]\scaps-admin cluid=REDACTED
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+736 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+609 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyservergroupclientadded invokerid=0 invokername=Another\sTeaSpeak\sserver\ssoftware\suser invokeruid sgid=43 clid=2 name=[mcp-test]\sthrowaway cluid=REDACTED
notifyclientneededpermissions permid=232 permvalue=1|permid=247 permvalue=1|permid=317 permvalue=1|permid=331 permvalue=1
notifyservergroupclientdeleted invokerid=0 invokername=Another\sTeaSpeak\sserver\ssoftware\suser invokeruid sgid=43 clid=2 name=[mcp-test]\sthrowaway cluid=REDACTED
notifyclientupdated clid=2 client_servergroups=43
error id=0 msg=ok return_code=0
```

- nota: mensaje parseado: notifyclientneededpermissions
**ts3** → `OK`

```text
privilegekeyuse token=<redacted>
```

```text
notifychannelcreated cid=6 cpid=0 channel_name=[mcp-test]\sroot channel_topic=[mcp-test]\sroot\stopic channel_codec=4 channel_codec_quality=8 channel_maxclients=24 channel_maxfamilyclients=-1 channel_order=4 channel_flag_permanent=1 channel_flag_semi_permanent=0 channel_flag_default=0 channel_flag_password=0 channel_codec_latency_factor=1 channel_codec_is_unencrypted=1 channel_delete_delay=60 channel_flag_maxclients_unlimited=0 channel_flag_maxfamilyclients_unlimited=1 channel_flag_maxfamilyclie…(+198 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelcreated cid=7 cpid=0 channel_name=[mcp-test]\ssub channel_topic=[mcp-test]\ssub\stopic channel_codec=4 channel_codec_quality=7 channel_maxclients=-1 channel_maxfamilyclients=-1 channel_order=6 channel_flag_permanent=1 channel_flag_semi_permanent=0 channel_flag_default=0 channel_flag_password=0 channel_codec_latency_factor=1 channel_codec_is_unencrypted=1 channel_delete_delay=60 channel_flag_maxclients_unlimited=1 channel_flag_maxfamilyclients_unlimited=1 channel_flag_maxfamilyclient…(+196 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychanneledited channel_topic=[mcp-test]\stopic\seditado cid=6 reasonid=10 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED
notifychannelmoved invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonid=1 cid=7 cpid=6 order=0
notifychannelgrouplist cgid=6 type=0 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50|cgid=7 type=0 name=Operator sortid=0 savedb=1 namemode=0 iconid=200 n_modifyp=75 n_member_addp=30 n_member_removep=30|cgid=8 type=0 name=Guest sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=75 n_member_addp=0 n_member_removep=0|cgid=12 type=1 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50…(+353 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelgrouplist cgid=6 type=0 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50|cgid=7 type=0 name=Operator sortid=0 savedb=1 namemode=0 iconid=200 n_modifyp=75 n_member_addp=30 n_member_removep=30|cgid=8 type=0 name=Guest sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=75 n_member_addp=0 n_member_removep=0|cgid=12 type=1 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50…(+362 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychanneldeleted cid=7 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonid=10
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+600 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+609 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+736 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+609 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyservergroupclientadded invokerid=0 invokername=Another\sTeaSpeak\sserver\ssoftware\suser invokeruid sgid=37 clid=2 name=[mcp-test]\sthrowaway cluid=REDACTED
notifyservergroupclientdeleted invokerid=0 invokername=Another\sTeaSpeak\sserver\ssoftware\suser invokeruid sgid=37 clid=2 name=[mcp-test]\sthrowaway cluid=REDACTED
notifyclientupdated clid=2 client_servergroups=37
error id=0 msg=ok return_code=0
```

#### consumo de la key

**teaspeak** → `OK`

- nota: privilegekeyuse ok: true
**ts3** → `OK`

- nota: privilegekeyuse ok: true

#### privilegekeyuse (re-uso: 3857 esperado)

**teaspeak** → `OK`

```text
privilegekeyuse token=<redacted>
```

```text
error id=0 msg=ok return_code=1
```
**ts3** → `OK`

```text
privilegekeyuse token=<redacted>
```

```text
notifyclientneededpermissions permid=232 permvalue=1|permid=247 permvalue=1|permid=317 permvalue=1|permid=331 permvalue=1
error id=0 msg=ok return_code=1
```

- nota: mensaje parseado: notifyclientneededpermissions

#### privilegekeydelete

**teaspeak** → `OK`

```text
privilegekeydelete token=<redacted>
```

```text
notifyservergroupclientadded invokerid=0 invokername=Another\sTeaSpeak\sserver\ssoftware\suser invokeruid sgid=43 clid=2 name=[mcp-test]\sthrowaway cluid=REDACTED
notifyservergroupclientdeleted invokerid=0 invokername=Another\sTeaSpeak\sserver\ssoftware\suser invokeruid sgid=43 clid=2 name=[mcp-test]\sthrowaway cluid=REDACTED
notifyclientupdated clid=2 client_servergroups=43
error id=0 msg=ok return_code=67
```
**ts3** → `OK`

```text
privilegekeydelete token=<redacted>
```

```text
error id=0 msg=ok return_code=67
```

#### tokendelete

**teaspeak** → `OK`

```text
tokendelete token=<redacted>
```

```text
error id=0 msg=ok return_code=68
```
**ts3** → `OK`

```text
tokendelete token=<redacted>
```

```text
error id=0 msg=ok return_code=68
```

#### tokenlist (verificación tras borrado)

**teaspeak** → `ERROR(1281) msg="sql empty result set"`

```text
tokenlist
```

```text
error id=1281 msg=sql\sempty\sresult\sset return_code=69
```
**ts3** → `ERROR(1281) msg="sql empty result set"`

```text
tokenlist
```

```text
error id=1281 msg=sql\sempty\sresult\sset return_code=69
```

#### verificación

**teaspeak** → `OK`

- nota: quedan tokens [mcp-test]: false
**ts3** → `OK`

- nota: quedan tokens [mcp-test]: false

### F. DB clients

#### clientdbfind (por nickname del admin)

**teaspeak** → `OK`

```text
clientdbfind pattern=[mcp-test]\scaps-admin
```

```text
notifyclientdbfind cldbid=4 client_unique_identifier=REDACTED client_nickname=[mcp-test]\scaps-admin client_lastconnected=1795653106 client_totalconnections=92
error id=0 msg=ok return_code=70
```

- nota: mensaje parseado: notifyclientdbfind
**ts3** → `OK`

```text
clientdbfind pattern=[mcp-test]\scaps-admin
```

```text
notifyclientdbfind cldbid=4 client_unique_identifier=REDACTED client_nickname=[mcp-test]\scaps-admin client_lastconnected=1795652621 client_totalconnections=73
error id=0 msg=ok return_code=70
```

- nota: mensaje parseado: notifyclientdbfind

#### clientdbfind nickname

**teaspeak** → `OK`

- nota: encontrado: true
**ts3** → `OK`

- nota: encontrado: true

#### clientdbfind (por uid del admin, -uid)

**teaspeak** → `OK`

```text
clientdbfind pattern=REDACTED -uid
```

```text
notifyclientdbfind cldbid=4 client_unique_identifier=REDACTED client_nickname=[mcp-test]\scaps-admin client_lastconnected=1795653106 client_totalconnections=92
error id=0 msg=ok return_code=71
```
**ts3** → `OK`

```text
clientdbfind pattern=REDACTED -uid
```

```text
notifyclientdbfind cldbid=4 client_unique_identifier=REDACTED client_nickname=[mcp-test]\scaps-admin client_lastconnected=1795652621 client_totalconnections=73
error id=0 msg=ok return_code=71
```

#### clientdbfind uid

**teaspeak** → `OK`

- nota: encontrado: true (uid tDfzrFwtOs… redactado en la evidencia)
**ts3** → `OK`

- nota: encontrado: true (uid tDfzrFwtOs… redactado en la evidencia)

#### clientdbinfo (propio)

**teaspeak** → `OK`

```text
clientdbinfo cldbid=4
```

```text
notifyclientdbinfo client_base64HashClientUID=REDACTED client_unique_identifier=REDACTED client_nickname=[mcp-test]\scaps-admin client_database_id=4 client_created=1795643858 client_lastconnected=1795653106 client_totalconnections=92 client_database_id=4 client_lastip=REDACTED client_icon_id=0 client_badges client_version=TeaClient\s1.5.6-2\samd64 client_platform=Linux hwid=REDACTED client_total_bytes_downlo…(+196 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=72
```
**ts3** → `OK`

```text
clientdbinfo cldbid=4
```

```text
notifyclientdbinfo client_base64HashClientUID=REDACTED client_unique_identifier=REDACTED client_nickname=[mcp-test]\scaps-admin client_database_id=4 client_created=1795643858 client_lastconnected=1795652621 client_totalconnections=73 client_database_id=4 client_lastip=REDACTED client_icon_id=0 client_badges client_version=3.?.?\s[Build:\s5680278000] client_platform=Windows hwid=REDACTED client_total_bytes_do…(+200 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=72
```

### L. Subscriptions

#### channelsubscribeall

**teaspeak** → `OK`

```text
channelsubscribeall
```

```text
notifychannelsubscribed es=9287 cid=1|es=9287 cid=2|es=9287 cid=3|es=9287 cid=5|es=0 cid=6
error id=0 msg=ok return_code=73
```
**ts3** → `OK`

```text
channelsubscribeall
```

```text
notifycliententerview cfid=0 reasonid=2 ctid=4 client_unique_identifier=REDACTED client_nickname=Im\sa\smusic\sbot! client_version=TeaMusic client_platform=internal client_input_muted=0 client_output_muted=0 client_outputonly_muted=0 client_input_hardware=1 client_output_hardware=1 client_meta_data client_is_recording=0 client_database_id=3 clid=1 client_channel_group_id=14 client_servergroups=11 client_totalconnections=0 client_away=0 client_away_message client_type=0 client_flag_avatar client_…(+1239 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelsubscribed es=8801 cid=1|es=8801 cid=2|es=8801 cid=3|es=0 cid=4|es=8801 cid=5|es=0 cid=6
error id=0 msg=ok return_code=73
```

#### respuesta de subscribeall

**teaspeak** → `OK`

- nota: 1 notifychannelsubscribed
**ts3** → `OK`

- nota: 1 notifychannelsubscribed

#### clientmove (desechable → canal [mcp-test])

**teaspeak** → `OK`

```text
clientmove clid=2 cid=6
```

```text
notifyclientmoved clid=2 cfid=4 ctid=6 reasonid=1 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonmsg
error id=0 msg=ok return_code=74
```
**ts3** → `OK`

```text
clientmove clid=2 cid=6
```

```text
notifyclientmoved clid=2 cfid=4 ctid=6 reasonid=1 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonmsg
error id=0 msg=ok return_code=74
```

#### notificaciones del movimiento

**teaspeak** → `OK`

- nota: 1 líneas notify; enterview=false leftview=false moved=true
**ts3** → `OK`

- nota: 1 líneas notify; enterview=false leftview=false moved=true

#### (notificaciones tras clientmove)

**teaspeak** → `OK`

```text
(recibidas tras clientmove del desechable)
```

```text
notifyclientmoved clid=2 cfid=4 ctid=6 reasonid=1 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonmsg
```
**ts3** → `OK`

```text
(recibidas tras clientmove del desechable)
```

```text
notifyclientmoved clid=2 cfid=4 ctid=6 reasonid=1 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonmsg
```

#### clientmove (desechable → default, limpieza)

**teaspeak** → `OK`

```text
clientmove clid=2 cid=4
```

```text
notifyclientmoved clid=2 cfid=6 ctid=4 reasonid=1 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonmsg
error id=0 msg=ok return_code=75
```
**ts3** → `OK`

```text
clientmove clid=2 cid=4
```

```text
notifyclientmoved clid=2 cfid=6 ctid=4 reasonid=1 invokerid=3 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonmsg
error id=0 msg=ok return_code=75
```

### G. serveredit

#### serveredit virtualserver_name (mismo valor)

**teaspeak** → `OK`

```text
serveredit virtualserver_name=Another\sTeaSpeak\sserver\ssoftware\suser
```

```text
error id=0 msg=ok return_code=76
```
**ts3** → `OK`

```text
serveredit virtualserver_name=Another\sTeaSpeak\sserver\ssoftware\suser
```

```text
error id=0 msg=ok return_code=76
```

#### serveredit virtualserver_welcomemessage (mismo valor)

**teaspeak** → `OK`

```text
serveredit virtualserver_welcomemessage=Welcome\son\sanother\sTeaSpeak\sserver.\s(Download\snow\sand\sa\slicense\sfee\sis\snot\syour\scup\sof\stea!\s[URL]www.teaspeak.de[\/URL])
```

```text
error id=0 msg=ok return_code=77
```
**ts3** → `OK`

```text
serveredit virtualserver_welcomemessage=Welcome\son\sanother\sTeaSpeak\sserver.\s(Download\snow\sand\sa\slicense\sfee\sis\snot\syour\scup\sof\stea!\s[URL]www.teaspeak.de[\/URL])
```

```text
error id=0 msg=ok return_code=77
```

### H. TeaSpeak-exclusive perms

#### servergroupaddperm b_client_music_create_temporary

**teaspeak** → `OK`

```text
servergroupaddperm sgid=43 permsid=b_client_music_create_temporary permvalue=1 permnegated=0 permskip=0
```

```text
error id=0 msg=ok return_code=78
```
**ts3** → `OK`

```text
servergroupaddperm sgid=37 permsid=b_client_music_create_temporary permvalue=1 permnegated=0 permskip=0
```

```text
error id=0 msg=ok return_code=78
```

#### servergroupaddperm b_playlist_create

**teaspeak** → `OK`

```text
servergroupaddperm sgid=43 permsid=b_playlist_create permvalue=1 permnegated=0 permskip=0
```

```text
error id=0 msg=ok return_code=79
```
**ts3** → `OK`

```text
servergroupaddperm sgid=37 permsid=b_playlist_create permvalue=1 permnegated=0 permskip=0
```

```text
error id=0 msg=ok return_code=79
```

#### servergroupaddperm b_video_screen

**teaspeak** → `OK`

```text
servergroupaddperm sgid=43 permsid=b_video_screen permvalue=1 permnegated=0 permskip=0
```

```text
error id=0 msg=ok return_code=80
```
**ts3** → `OK`

```text
servergroupaddperm sgid=37 permsid=b_video_screen permvalue=1 permnegated=0 permskip=0
```

```text
error id=0 msg=ok return_code=80
```

#### servergroupaddperm i_client_max_channels

**teaspeak** → `OK`

```text
servergroupaddperm sgid=43 permsid=i_client_max_channels permvalue=10 permnegated=0 permskip=0
```

```text
error id=0 msg=ok return_code=81
```
**ts3** → `OK`

```text
servergroupaddperm sgid=37 permsid=i_client_max_channels permvalue=10 permnegated=0 permskip=0
```

```text
error id=0 msg=ok return_code=81
```

#### servergroupaddperm b_client_query_create

**teaspeak** → `OK`

```text
servergroupaddperm sgid=43 permsid=b_client_query_create permvalue=1 permnegated=0 permskip=0
```

```text
error id=0 msg=ok return_code=82
```
**ts3** → `OK`

```text
servergroupaddperm sgid=37 permsid=b_client_query_create permvalue=1 permnegated=0 permskip=0
```

```text
error id=0 msg=ok return_code=82
```

#### servergrouppermlist -permsid (lectura de vuelta)

**teaspeak** → `OK`

```text
servergrouppermlist sgid=43 -permsid
```

```text
notifyservergrouppermlist sgid=43 permsid=b_group_is_permanent permvalue=1 permnegated=0 permskip=0|permsid=i_client_max_channels permvalue=10 permnegated=0 permskip=0|permsid=b_client_music_create_temporary permvalue=1 permnegated=0 permskip=0|permsid=b_playlist_create permvalue=1 permnegated=0 permskip=0|permsid=b_video_screen permvalue=1 permnegated=0 permskip=0|permsid=b_client_query_create permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=83
```

- nota: mensaje parseado: notifyservergrouppermlist
**ts3** → `OK`

```text
servergrouppermlist sgid=37 -permsid
```

```text
notifyservergrouppermlist sgid=37 permsid=b_group_is_permanent permvalue=1 permnegated=0 permskip=0|permsid=i_client_max_channels permvalue=10 permnegated=0 permskip=0|permsid=b_client_̲music_create_temporary permvalue=1 permnegated=0 permskip=0|permsid=b_̲playlist_create permvalue=1 permnegated=0 permskip=0|permsid=b_video_screen permvalue=1 permnegated=0 permskip=0|permsid=b_client_query_create permvalue=1 permnegated=0 permskip=0
error id=0 msg=ok return_code=83
```

- nota: mensaje parseado: notifyservergrouppermlist

#### lectura de los 5 exclusivos

**teaspeak** → `OK`

- nota: b_client_music_create_temporary=true, b_playlist_create=true, b_video_screen=true, i_client_max_channels=true, b_client_query_create=true
**ts3** → `OK`

- nota: b_client_music_create_temporary=true, b_playlist_create=true, b_video_screen=true, i_client_max_channels=true, b_client_query_create=true

#### servergroupdelperm LOTE (5 exclusivos)

**teaspeak** → `OK`

```text
servergroupdelperm sgid=43 permsid=b_client_music_create_temporary|permsid=b_playlist_create|permsid=b_video_screen|permsid=i_client_max_channels|permsid=b_client_query_create
```

```text
error id=0 msg=ok return_code=84|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok
```
**ts3** → `OK`

```text
servergroupdelperm sgid=37 permsid=b_client_music_create_temporary|permsid=b_playlist_create|permsid=b_video_screen|permsid=i_client_max_channels|permsid=b_client_query_create
```

```text
error id=0 msg=ok return_code=84|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok|id=0 msg=ok
```

### B. Server groups

#### servergroupdelete (grupo original, tras H)

**teaspeak** → `OK`

```text
servergroupdel sgid=43 force=1
```

```text
notifyclientupdated clid=2 client_servergroups=11
error id=0 msg=ok return_code=85
```
**ts3** → `OK`

```text
servergroupdel sgid=37 force=1
```

```text
notifyclientupdated clid=2 client_servergroups=11
error id=0 msg=ok return_code=85
```

### F. DB clients

#### clientdbdelete (desechable cldbid=34)

**teaspeak** → `OK`

```text
clientdbdelete cldbid=34
```

```text
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+479 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyclientleftview reasonmsg reasonid=8 clid=2 cfid=4 ctid=0
error id=0 msg=ok return_code=86
```

#### clientdbdelete

**teaspeak** → `OK`

- nota: cldbid 34 borrado de la DB
**ts3** → `OK`

- nota: cldbid 28 borrado de la DB

### I. Negative tests (guest)

#### [mcp-test] guest-neg: con el admin conectado

**teaspeak** → `ERROR(521) msg="too many clones already connected"`

```text
(handshake, sin comando)
```

```text
error id=521 msg=too\smany\sclones\salready\sconnected extra_msg=too\smany\sclones\sconnected\s(ip)
```

- nota: se reintenta con el admin desconectado (límite de clones)
**ts3** → `ERROR(521) msg="too many clones already connected"`

```text
(handshake, sin comando)
```

```text
error id=521 msg=too\smany\sclones\salready\sconnected extra_msg=too\smany\sclones\sconnected\s(ip)
```

- nota: se reintenta con el admin desconectado (límite de clones)

#### sesión guest

**teaspeak** → `OK`

- nota: cldbid=35 grupos del invitado: [11] (sin admin)
**ts3** → `OK`

- nota: cldbid=29 grupos del invitado: [11] (sin admin)

#### guest: channelcreate (2568 esperado)

**teaspeak** → `ERROR(2568) failed_permid=83 msg="insufficient client permissions"`

```text
channelcreate channel_name=[mcp-test]\sneg-test channel_flag_temporary=1
```

```text
notifycliententerview cfid=0 reasonid=2 ctid=4 client_unique_identifier=REDACTED client_nickname=Im\sa\smusic\sbot! client_version=TeaMusic client_platform=internal client_input_muted=0 client_output_muted=0 client_outputonly_muted=0 client_input_hardware=1 client_output_hardware=1 client_meta_data client_is_recording=0 client_database_id=3 clid=1 client_channel_group_id=14 client_servergroups=11 client_totalconnections=0 client_away=0 client_away_message client_type=0 client_type_exact=4 client…(+526 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyclientneededpermissions permid=37 permvalue=50|permid=39 permvalue=1|permid=92 permvalue=1|permid=93 permvalue=1|permid=95 permvalue=1|permid=96 permvalue=1|permid=98 permvalue=7|permid=99 permvalue=1|permid=100 permvalue=1|permid=104 permvalue=1|permid=159 permvalue=10|permid=207 permvalue=200000|permid=208 permvalue=-1|permid=226 permvalue=1|permid=307 permvalue=1|permid=320 permvalue=5|permid=352 permvalue=25|permid=356 permvalue=-1|permid=357 permvalue=-1
notifychannelsubscribed es=0 cid=4
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+479 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelgrouplist cgid=6 type=0 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50|cgid=7 type=0 name=Operator sortid=0 savedb=1 namemode=0 iconid=200 n_modifyp=75 n_member_addp=30 n_member_removep=30|cgid=8 type=0 name=Guest sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=75 n_member_addp=0 n_member_removep=0|cgid=12 type=1 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50…(+362 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=2568 msg=insufficient\sclient\spermissions failed_permid=83 return_code=0
```

- nota: mensaje parseado: notifyclientneededpermissions
**ts3** → `ERROR(2568) failed_permid=83 msg="insufficient client permissions"`

```text
channelcreate channel_name=[mcp-test]\sneg-test channel_flag_temporary=1
```

```text
error id=2568 msg=insufficient\sclient\spermissions failed_permid=83 return_code=0
```

#### guest: channelcreate (2568 esperado) (permid)

**teaspeak** → `OK`

- nota: failed_permid=83 → permiso "i_channel_max_depth" (permissionlist D1)
**ts3** → `OK`

- nota: failed_permid=83 → permiso "i_channel_max_depth" (permissionlist D1)

#### guest: servergroupaddperm sgid=9 (2568 esperado)

**teaspeak** → `ERROR(2568) failed_permid=175 msg="insufficient client permissions"`

```text
servergroupaddperm sgid=9 permsid=b_channel_create_temporary permvalue=1 permnegated=0 permskip=0
```

```text
error id=2568 msg=insufficient\sclient\spermissions failed_permid=175 return_code=1
```
**ts3** → `ERROR(2568) failed_permid=175 msg="insufficient client permissions"`

```text
servergroupaddperm sgid=9 permsid=b_channel_create_temporary permvalue=1 permnegated=0 permskip=0
```

```text
error id=2568 msg=insufficient\sclient\spermissions failed_permid=175 return_code=1
```

#### guest: servergroupaddperm sgid=9 (2568 esperado) (permid)

**teaspeak** → `OK`

- nota: failed_permid=175 → permiso "i_server_group_modify_power" (permissionlist D1)
**ts3** → `OK`

- nota: failed_permid=175 → permiso "i_server_group_modify_power" (permissionlist D1)

#### guest: channelcreate con propiedad inventada

**teaspeak** → `ERROR(2568) failed_permid=83 msg="insufficient client permissions"`

```text
channelcreate channel_name=[mcp-test]\sbadprop bogus_property=1
```

```text
error id=2568 msg=insufficient\sclient\spermissions failed_permid=83 return_code=2
```
**ts3** → `ERROR(2568) failed_permid=83 msg="insufficient client permissions"`

```text
channelcreate channel_name=[mcp-test]\sbadprop bogus_property=1
```

```text
error id=2568 msg=insufficient\sclient\spermissions failed_permid=83 return_code=2
```

#### guest: channelcreate con propiedad inventada (permid)

**teaspeak** → `OK`

- nota: failed_permid=83 → permiso "i_channel_max_depth" (permissionlist D1)
**ts3** → `OK`

- nota: failed_permid=83 → permiso "i_channel_max_depth" (permissionlist D1)

#### admin reconectado

**teaspeak** → `OK`

- nota: clid nuevo: 2 (cldbid 4 estable)
**ts3** → `OK`

- nota: clid nuevo: 2 (cldbid 4 estable)

#### admin: channelcreate con propiedad inventada

**teaspeak** → `OK`

```text
channelcreate channel_name=[mcp-test]\sbadprop-admin bogus_property=1
```

```text
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+479 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelgrouplist cgid=6 type=0 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50|cgid=7 type=0 name=Operator sortid=0 savedb=1 namemode=0 iconid=200 n_modifyp=75 n_member_addp=30 n_member_removep=30|cgid=8 type=0 name=Guest sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=75 n_member_addp=0 n_member_removep=0|cgid=12 type=1 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50…(+362 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelcreated cid=7 cpid=0 channel_name=[mcp-test]\sbadprop-admin channel_topic channel_codec=4 channel_codec_quality=7 channel_maxclients=-1 channel_maxfamilyclients=-1 channel_order=6 channel_flag_permanent=0 channel_flag_semi_permanent=0 channel_flag_default=0 channel_flag_password=0 channel_codec_latency_factor=1 channel_codec_is_unencrypted=1 channel_delete_delay=60 channel_flag_maxclients_unlimited=1 channel_flag_maxfamilyclients_unlimited=1 channel_flag_maxfamilyclients_inherited=0…(+361 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelsubscribed es=0 cid=7
notifyclientmoved clid=2 cfid=4 ctid=7 reasonid=0 reasonmsg=channel\screated
notifyclientupdated clid=2 client_channel_group_id=12 client_channel_group_inherited_channel_id=7
notifybroadcastvideo 
error id=0 msg=ok return_code=0
```
**ts3** → `OK`

```text
channelcreate channel_name=[mcp-test]\sbadprop-admin bogus_property=1
```

```text
notifyclientneededpermissions permid=24 permvalue=1|permid=29 permvalue=1|permid=36 permvalue=1|permid=39 permvalue=1|permid=40 permvalue=1|permid=41 permvalue=1|permid=49 permvalue=1|permid=50 permvalue=1|permid=52 permvalue=1|permid=53 permvalue=1|permid=54 permvalue=1|permid=55 permvalue=1|permid=56 permvalue=1|permid=57 permvalue=1|permid=58 permvalue=1|permid=59 permvalue=1|permid=60 permvalue=1|permid=61 permvalue=1|permid=62 permvalue=1|permid=63 permvalue=1|permid=64 permvalue=1|permid=6…(+3764 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+479 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelgrouplist cgid=6 type=0 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50|cgid=7 type=0 name=Operator sortid=0 savedb=1 namemode=0 iconid=200 n_modifyp=75 n_member_addp=30 n_member_removep=30|cgid=8 type=0 name=Guest sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=75 n_member_addp=0 n_member_removep=0|cgid=12 type=1 name=Channel\sAdmin sortid=0 savedb=1 namemode=0 iconid=100 n_modifyp=75 n_member_addp=50 n_member_removep=50…(+362 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelcreated cid=7 cpid=0 channel_name=[mcp-test]\sbadprop-admin channel_topic channel_codec=4 channel_codec_quality=7 channel_maxclients=-1 channel_maxfamilyclients=-1 channel_order=6 channel_flag_permanent=0 channel_flag_semi_permanent=0 channel_flag_default=0 channel_flag_password=0 channel_codec_latency_factor=1 channel_codec_is_unencrypted=1 channel_delete_delay=60 channel_flag_maxclients_unlimited=1 channel_flag_maxfamilyclients_unlimited=1 channel_flag_maxfamilyclients_inherited=0…(+183 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelsubscribed es=0 cid=7
notifyclientmoved clid=2 cfid=4 ctid=7 reasonid=0 reasonmsg=channel\screated
error id=0 msg=ok return_code=0
```

- nota: mensaje parseado: notifyclientneededpermissions

#### WARN propiedad ignorada

**teaspeak** → `OK`

- nota: el server IGNORÓ la propiedad inventada y creó el canal; se barre luego
**ts3** → `OK`

- nota: el server IGNORÓ la propiedad inventada y creó el canal; se barre luego

#### admin: channeledit con valor inválido

**teaspeak** → `ERROR(1283) msg="sql no modifications"`

```text
channeledit cid=6 channel_maxclients=notanumber
```

```text
error id=1283 msg=sql\sno\smodifications return_code=1
```
**ts3** → `ERROR(1283) msg="sql no modifications"`

```text
channeledit cid=6 channel_maxclients=notanumber
```

```text
notifybroadcastvideo 
notifyclientupdated clid=2 client_channel_group_id=12 client_channel_group_inherited_channel_id=7
error id=1283 msg=sql\sno\smodifications return_code=1
```

### M. Extra evidence

#### clientinfo (respuesta notifyclientinfo, quirk 0.3)

**teaspeak** → `OK`

```text
clientinfo clid=2
```

```text
notifyclientinfo client_unique_identifier=REDACTED client_nickname=[mcp-test]\scaps-admin client_version=TeaClient\s1.5.6-2\samd64 client_platform=11 client_input_muted=0 client_output_muted=172.18.0.3 client_outputonly_muted=0 client_input_hardware=1 client_output_hardware=1 client_meta_data client_is_recording=0 client_login_name=[mcp-test]\scaps-admin client_database_id=4 clid=2 client_channel_group_id=12 client_servergroups=9 client_created=1795643858 client_lastconnected=1795653109 client_t…(+1564 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=2
```
**ts3** → `OK`

```text
clientinfo clid=2
```

```text
notifyclientinfo client_unique_identifier=REDACTED client_nickname=[mcp-test]\scaps-admin client_version=3.?.?\s[Build:\s5680278000] client_platform=10 client_input_muted=0 client_output_muted=172.18.0.3 client_outputonly_muted=0 client_input_hardware=1 client_output_hardware=1 client_meta_data client_is_recording=0 client_login_name=[mcp-test]\scaps-admin client_database_id=4 clid=2 client_channel_group_id=12 client_servergroups=9 client_created=1795643858 client_lastconnected=1795652623 client…(+1268 chars truncados para el doc; línea completa en caps_<modo>.json)
error id=0 msg=ok return_code=2
```

#### formato de clientinfo

**teaspeak** → `OK`

- nota: respuesta con prefijo notify: true (TS3 responde `clientinfo`)
**ts3** → `OK`

- nota: respuesta con prefijo notify: true (TS3 responde `clientinfo`)

#### version (comando barato para el antiflood)

**teaspeak** → `OK`

```text
version
```

```text
version=1.5.6 build_count=0 build=1622030009 platform=Linux
error id=0 msg=ok return_code=3
```
**ts3** → `OK`

```text
version
```

```text
version=1.5.6 build_count=0 build=1622030009 platform=Linux
error id=0 msg=ok return_code=3
```

#### formato de version

**teaspeak** → `OK`

- nota: respuesta ok: true · primera línea: "version=1.5.6 build_count=0 build=1622030009 platform=Linux"
**ts3** → `OK`

- nota: respuesta ok: true · primera línea: "version=1.5.6 build_count=0 build=1622030009 platform=Linux"

### Cleanup

#### clientmove (admin → default)

**teaspeak** → `OK`

```text
clientmove clid=2 cid=4
```

```text
notifyclientmoved clid=2 cfid=7 ctid=4 reasonid=0 reasonmsg
notifybroadcastvideo 
error id=0 msg=ok return_code=4
```
**ts3** → `OK`

```text
clientmove clid=2 cid=4
```

```text
notifycliententerview cfid=0 reasonid=2 ctid=4 client_unique_identifier=REDACTED client_nickname=Im\sa\smusic\sbot! client_version=TeaMusic client_platform=internal client_input_muted=0 client_output_muted=0 client_outputonly_muted=0 client_input_hardware=1 client_output_hardware=1 client_meta_data client_is_recording=0 client_database_id=3 clid=1 client_channel_group_id=14 client_servergroups=11 client_totalconnections=0 client_away=0 client_away_message client_type=0 client_flag_avatar client_…(+379 chars truncados para el doc; línea completa en caps_<modo>.json)
notifychannelsubscribed es=0 cid=4
notifyclientmoved clid=2 cfid=7 ctid=4 reasonid=0 reasonmsg
notifybroadcastvideo 
notifyclientupdated clid=2 client_channel_group_id=14 client_channel_group_inherited_channel_id=0
error id=0 msg=ok return_code=4
```

### A. Channels

#### channeldelete (barrido, hijo primero)

**teaspeak** → `OK`

```text
channeldelete cid=7 force=1
```

```text
notifychanneldeleted cid=7 invokerid=2 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonid=10
error id=0 msg=ok return_code=7
```
**ts3** → `OK`

```text
channeldelete cid=7 force=1
```

```text
notifychanneldeleted cid=7 invokerid=2 invokername=[mcp-test]\scaps-admin invokeruid=REDACTED reasonid=10
error id=0 msg=ok return_code=7
```

#### channelgroupdel (barrido)

**teaspeak** → `OK`

```text
channelgroupdel cgid=42 force=1
```

```text
error id=0 msg=ok return_code=11
```
**ts3** → `OK`

```text
channelgroupdel cgid=36 force=1
```

```text
error id=0 msg=ok return_code=11
```

### J. Antiflood

#### serverinfo (ajustes antiflood)

**teaspeak** → `UNSUPPORTED`

```text
serverinfo
```

```text
error id=256 msg=command\snot\sfound return_code=13
```

#### ajustes antiflood ilegibles

**teaspeak** → `OK`

- nota: serverinfo no está en el protocolo de cliente (256) y no hay alternativa: la medición del ramp es la fuente

#### Server Admin

**teaspeak** → `OK`

- nota: b_client_ignore_antiflood presente en sgid 9: true

### I. Negative tests (guest)

#### guest conectó con el admin arriba

**teaspeak** → `OK`

- nota: [mcp-test] flood-guest: sin rechazo de clones (hwid propio por sesión)

### J. Antiflood

#### sesión del ramp admin

**teaspeak** → `OK`

- nota: flood-admin (sesión fresca)

### K. IP limit

#### conexión secuencial #7 rechazada

**teaspeak** → `ERROR(518) msg="not logged in"`

```text
(handshake, sin comando)
```

```text
error id=518 msg=not\slogged\sin
```

#### guest a +1s del probe: RECHAZADO

**teaspeak** → `ERROR(521) msg="too many clones already connected"`

```text
(handshake, sin comando)
```

```text
error id=521 msg=too\smany\sclones\salready\sconnected extra_msg=too\smany\sclones\sconnected\s(ip)
```

- nota: límite de clones por IP (i_client_max_clones_ip, ventana temporal)

#### guest a +6s del probe: RECHAZADO

**teaspeak** → `ERROR(521) msg="too many clones already connected"`

```text
(handshake, sin comando)
```

```text
error id=521 msg=too\smany\sclones\salready\sconnected extra_msg=too\smany\sclones\sconnected\s(ip)
```

- nota: límite de clones por IP (i_client_max_clones_ip, ventana temporal)

#### guest a +11s del probe: RECHAZADO

**teaspeak** → `ERROR(521) msg="too many clones already connected"`

```text
(handshake, sin comando)
```

```text
error id=521 msg=too\smany\sclones\salready\sconnected extra_msg=too\smany\sclones\sconnected\s(ip)
```

- nota: límite de clones por IP (i_client_max_clones_ip, ventana temporal)

#### guest a +21s del probe: RECHAZADO

**teaspeak** → `ERROR(521) msg="too many clones already connected"`

```text
(handshake, sin comando)
```

```text
error id=521 msg=too\smany\sclones\salready\sconnected extra_msg=too\smany\sclones\sconnected\s(ip)
```

- nota: límite de clones por IP (i_client_max_clones_ip, ventana temporal)

#### guest a +31s del probe: ACEPTADO

**teaspeak** → `OK`

- nota: el guest entró: la conexión co-IP ya no cuenta para el límite de clones

#### guest inmediato con todo desconectado: ACEPTADO

**teaspeak** → `OK`

- nota: el guest entró: la conexión co-IP ya no cuenta para el límite de clones

#### resultado

**teaspeak** → `OK`

- nota: secuencial: 7/8 abiertas; burst: 0/0; rechazo: id=518 msg="not logged in"

### Cleanup

#### reconexión del admin tras J/K

**teaspeak** → `OK`

- nota: socket limpio antes del barrido final (la tormenta de conexiones de K satura la conexión del admin en el server)

#### clientdblist (barrido DB)

**teaspeak** → `OK`

- nota: 0 filas [mcp-test] además de las conocidas: []
**ts3** → `OK`

- nota: 7 filas [mcp-test] además de las conocidas: ["15 \"[mcp-test] guest-neg\"", "21 \"[mcp-test] guest-neg\"", "22 \"[mcp-test] flood-guest\"", "23 \"[mcp-test] clone-guest\"", "25 \"[mcp-test] guest-neg\"", "26 \"[mcp-test] flood-guest\"", "27 \"[mcp-test] clone-guest\""]

#### clientdbdelete (barrido cldbid=35, intento 1)

**teaspeak** → `OK`

```text
clientdbdelete cldbid=35
```

```text
error id=0 msg=ok return_code=1
```

#### clientdbdelete (barrido cldbid=36, intento 1)

**teaspeak** → `OK`

```text
clientdbdelete cldbid=36
```

```text
error id=0 msg=ok return_code=2
```

#### clientdbdelete (barrido cldbid=37, intento 1)

**teaspeak** → `OK`

```text
clientdbdelete cldbid=37
```

```text
error id=0 msg=ok return_code=3
```

#### verificación final

**teaspeak** → `OK`

- nota: cero [mcp-test] en los 4 listados + clientdblist: true (borrados: 7 entidades)
**ts3** → `OK`

- nota: cero [mcp-test] en los 4 listados + clientdblist: true (borrados: 12 entidades)

### F. DB clients

#### clientdbdelete (desechable cldbid=28)

**ts3** → `OK`

```text
clientdbdelete cldbid=28
```

```text
notifyservergrouplist sgid=1 type=2 name=Guest\sServer\sQuery sortid=0 savedb=0 namemode=0 iconid=0 n_modifyp=100 n_member_addp=0 n_member_removep=0|sgid=2 type=2 name=Admin\sServer\sQuery sortid=0 savedb=1 namemode=0 iconid=500 n_modifyp=100 n_member_addp=100 n_member_removep=100|sgid=3 type=0 name=Server\sAdmin sortid=0 savedb=1 namemode=0 iconid=300 n_modifyp=75 n_member_addp=75 n_member_removep=75|sgid=4 type=0 name=Normal sortid=0 savedb=1 namemode=0 iconid=0 n_modifyp=75 n_member_addp=60 n…(+479 chars truncados para el doc; línea completa en caps_<modo>.json)
notifyclientleftview reasonmsg reasonid=8 clid=2 cfid=4 ctid=0
error id=0 msg=ok return_code=86
```

### Cleanup

#### clientdbdelete (barrido cldbid=15, intento 1)

**ts3** → `OK`

```text
clientdbdelete cldbid=15
```

```text
error id=0 msg=ok return_code=14
```

#### clientdbdelete (barrido cldbid=21, intento 1)

**ts3** → `OK`

```text
clientdbdelete cldbid=21
```

```text
error id=0 msg=ok return_code=15
```

#### clientdbdelete (barrido cldbid=22, intento 1)

**ts3** → `OK`

```text
clientdbdelete cldbid=22
```

```text
error id=0 msg=ok return_code=16
```

#### clientdbdelete (barrido cldbid=23, intento 1)

**ts3** → `OK`

```text
clientdbdelete cldbid=23
```

```text
error id=0 msg=ok return_code=17
```

#### clientdbdelete (barrido cldbid=25, intento 1)

**ts3** → `OK`

```text
clientdbdelete cldbid=25
```

```text
error id=0 msg=ok return_code=18
```

#### clientdbdelete (barrido cldbid=26, intento 1)

**ts3** → `OK`

```text
clientdbdelete cldbid=26
```

```text
error id=0 msg=ok return_code=19
```

#### clientdbdelete (barrido cldbid=27, intento 1)

**ts3** → `OK`

```text
clientdbdelete cldbid=27
```

```text
error id=0 msg=ok return_code=20
```

#### clientdbdelete (barrido cldbid=29, intento 1)

**ts3** → `OK`

```text
clientdbdelete cldbid=29
```

```text
error id=0 msg=ok return_code=21
```

## J. Antiflood (medición, modo teaspeak)

- rol saturado: **admin** · tasa alcanzada: **96 cmd/s** · comandos: 750
- primer error: `ninguno`
- ¿conexión muerta?: **false** · ¿recuperada tras esperar?: **Some(true)**
- fases: 2 cmd/s → 6; 4 cmd/s → 12; 8 cmd/s → 24; 16 cmd/s → 47; 32 cmd/s → 93; 48 cmd/s → 136; 64 cmd/s → 177; 96 cmd/s → 255

## K. Límite de conexiones por IP (medición, modo teaspeak)

- secuenciales abiertas: **7/8** · burst concurrente abierto: **0/0**
- primer rechazo: id=**518** msg=`not logged in`
  - línea: `error id=518 msg=not\slogged\sin`
- K2 (ventana de clones): el server rechaza conexiones invitado co-IP recientes con `error id=521 msg=too\smany\sclones\salready\sconnected extra_msg=too\smany\sclones\sconnected\s(ip)`
  - rechazados: guest a +1s del probe: RECHAZADO; guest a +6s del probe: RECHAZADO; guest a +11s del probe: RECHAZADO; guest a +21s del probe: RECHAZADO; aceptados: guest a +31s del probe: ACEPTADO; guest inmediato con todo desconectado: ACEPTADO
- nota: conexiones previas desde la IP al empezar: 1 (caps-admin; las sesiones de J ya están cerradas)
- nota: config del fixture: voice.client_connect_limit=10 (intentos de conexión/s por IP; docker/teaspeak/NOTES.md); i_client_max_clones_{ip,uid} del admin decide el límite real de simultáneas (ver D2)

## Limpieza y verificación final

- entidades `[mcp-test]` borradas: 7
- `channellist` → 0 restantes `[mcp-test]`
- `servergrouplist` → 0 restantes `[mcp-test]`
- `channelgrouplist` → 0 restantes `[mcp-test]`
- `tokenlist` → 0 restantes `[mcp-test]`
- `clientdblist [mcp-test]` → 0 restantes `[mcp-test]`
- **veredicto: cero [mcp-test]**
