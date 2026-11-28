//! Tests EN VIVO de [`SnapshotSource`] sobre `LiveServerApi` (tarea 3.1 sobre
//! la impl real de 2.2) contra el fixture local (servicio `teaspeak` de
//! compose.dev.yaml, TeaSpeak 1.5.6 en `teaspeak:9987`), con el perfil
//! `local` ENROLADO como admin en `./.data/bot-edicion/` (identidad cifrada
//! con age; la passphrase llega en `BOT_EDICION_MASTER_KEY` vía env_file del
//! compose).
//!
//! Verifica los DOS comandos que 0.4 nunca ejercitó:
//! * `servergroupclientlist sgid=` — membresías PERSISTENTES (incluye
//!   miembros DESCONECTADOS: la limitación de `FakeServer` queda cubierta).
//! * `channelgroupclientlist` — asignaciones `cid/cgid/cldbid` de la base.
//!
//! Ejecutar DENTRO del contenedor dev, desde la raíz del proyecto:
//!
//! ```text
//! docker compose -f compose.dev.yaml run --rm dev \
//!   cargo test -p bed-core --features live -- --test-threads=1 snapshot_live
//! ```
//!
//! Disciplina del arnés (plan §6, patrón de 2.2 `live_api.rs`):
//! * Toda entidad lleva el prefijo `[mcp-test] 31` (espacio de 3.x); al final
//!   cada test verifica con listados FRESCOS que quedan cero.
//! * El guest desechable entra ANTES que el admin (caps F/I: límite de
//!   clones co-IP) y su fila de la base se borra con `clientdbdelete`.
//! * `--test-threads=1`: todos comparten el fixture y la identidad admin.
//! * Sin `BOT_EDICION_MASTER_KEY` los tests se SALTAN con motivo.
//! * La identidad admin es PRECIOSA: jamás se imprime ni se reescribe.
//! * Recuperación si un run rompe el fixture: host → `scripts/ts-reset.sh`,
//!   re-enrolar `cargo run -p bot-edicion -- enroll --profile local --host
//!   teaspeak --port 9987` con `BOT_EDICION_PRIVILEGE_KEY` de
//!   `./.data/teaspeak/admin_token.txt`.
//!
//! # Hallazgos live que condicionan el orden
//!
//! * El fixture rechaza conexiones seguidas con `error id=530` (join rate
//!   limit) y clonas co-IP con `error id=521`: cada conexión lleva PAUSA y
//!   reintentos (patrón 1.3/2.2).
//! * TeaSpeak mueve al CREADOR dentro del canal que crea (quirk caps A/M):
//!   antes de borrar el canal de prueba se saca al admin con `clientmove`.
#![cfg(feature = "live")]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bed_conn::codec::CommandBuilder;
use bed_conn::connection::{BedConnection, ConnectParams};
use bed_conn::error::TsError;
use bed_conn::identity::{self, Identity};
use bed_conn::secrets::AgeFileStore;

use bed_core::api::{ApiError, ServerApi};
use bed_core::live::LiveServerApi;
use bed_core::model::{ChannelProps, GroupKind};
use bed_core::snapshot::{Snapshot, SnapshotSource, capture};

/// Dirección del fixture (servicio `teaspeak` de compose.dev.yaml).
const ADDRESS: &str = "teaspeak:9987";
/// Env con la passphrase age (env_file del compose).
const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
/// Env opcional que reubica el directorio de datos (igual que la CLI 1.6).
const DATA_DIR_ENV: &str = "BOT_EDICION_DATA_DIR";
/// Perfil enrolado como admin en el fixture local.
const PROFILE: &str = "local";
/// Prefijo de TODA entidad que crean estos tests (G5; espacio 3.x).
const TEST: &str = "[mcp-test] 31";
/// Nickname del guest desechable de este arnés.
const GUEST_NICK: &str = "[mcp-test] 31 snap-guest";
/// Apodo del EDITOR (D9; se lee el prefijo del profiles.toml real).
const DEFAULT_NICKNAME_PREFIX: &str = "Bot Edicion";

/// Plazo de comando (igual que 1.3).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
/// Pausa antes de conectar (asentamiento del conteo de clones por uid).
const CONNECT_SETTLE: Duration = Duration::from_secs(2);
/// Reintentos de conexión ante el 530/521 del fixture (patrón 1.3/2.2).
const RETRY_ATTEMPTS: usize = 8;
const RETRY_PAUSE: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Helpers de entorno y conexión (patrón de 2.2 live_api.rs)
// ---------------------------------------------------------------------------

/// `true` si la variable existe y no es vacía.
fn hay_env(name: &str) -> bool {
    std::env::var(name)
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

/// Requisitos del entorno; `None` = saltar los tests con motivo impreso.
fn requisitos() -> Option<()> {
    if !hay_env(MASTER_KEY_ENV) {
        eprintln!(
            "SKIP: {MASTER_KEY_ENV} no está definida: los tests live del snapshot necesitan \
             descifrar la identidad del perfil local (env_file del compose)"
        );
        return None;
    }
    Some(())
}

/// Directorio de datos del bot (env o `./.data/bot-edicion`; el CWD de los
/// tests es el PAQUETE, se ancla con CARGO_MANIFEST_DIR).
fn data_dir() -> PathBuf {
    std::env::var_os(DATA_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.data/bot-edicion")
        })
}

/// Prefijo de nickname del perfil `local` leído del `profiles.toml` REAL
/// (mismo escaneo mínimo que 2.2: bed-core no puede depender de toml).
fn nickname_prefix() -> String {
    let path = data_dir().join("profiles.toml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return DEFAULT_NICKNAME_PREFIX.to_owned();
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("nickname_prefix")
            && let Some(value) = rest
                .trim_start()
                .strip_prefix('=')
                .map(|v| v.trim())
                .and_then(|v| v.strip_prefix('"'))
                .and_then(|v| v.strip_suffix('"'))
        {
            return value.to_owned();
        }
    }
    DEFAULT_NICKNAME_PREFIX.to_owned()
}

/// Nickname del EDITOR (D9): "<prefijo> (EDITOR)".
fn editor_nickname() -> String {
    format!("{} (EDITOR)", nickname_prefix())
}

/// Descifra la identidad del perfil `local` (age + master key del env).
/// NUNCA imprime el material: los errores de las capas 1.4 solo llevan ruta.
fn load_local_identity() -> Identity {
    let key = std::env::var(MASTER_KEY_ENV).expect("requisitos ya la validó");
    let path = data_dir()
        .join("profiles")
        .join(PROFILE)
        .join("identity.age");
    let plaintext = AgeFileStore
        .load(&path, &key)
        .unwrap_or_else(|e| panic!("no se pudo descifrar {}: {e}", path.display()));
    let text = String::from_utf8(plaintext).expect("la identidad es UTF-8");
    identity::from_export_string(&text).expect("la identidad del perfil local es válida")
}

/// `BedConnection::connect` con reintentos (530/521 del fixture).
async fn connect_with_retries(params: ConnectParams) -> BedConnection {
    let mut last = String::from("sin intentos");
    for attempt in 1..=RETRY_ATTEMPTS {
        match BedConnection::connect(params.clone()).await {
            Ok(con) => return con,
            Err(e) => last = e.to_string(),
        }
        eprintln!("  intento {attempt}/{RETRY_ATTEMPTS} de conexión falló: {last}");
        if attempt < RETRY_ATTEMPTS {
            tokio::time::sleep(RETRY_PAUSE).await;
        }
    }
    panic!("connect no logró conexión tras {RETRY_ATTEMPTS} intentos: {last}");
}

/// Conecta el EDITOR (perfil `local`) y devuelve el `LiveServerApi`.
async fn connect_admin() -> LiveServerApi {
    tokio::time::sleep(CONNECT_SETTLE).await;
    let params = ConnectParams::new(ADDRESS, editor_nickname(), load_local_identity())
        .command_timeout(COMMAND_TIMEOUT);
    LiveServerApi::new(Arc::new(connect_with_retries(params).await))
}

/// Conecta el guest desechable de este arnés (identidad FRESCA en memoria;
/// NUNCA la identidad admin) y devuelve (conexión, cldbid del Book).
async fn connect_guest() -> (BedConnection, u32) {
    let params = ConnectParams::new(ADDRESS, GUEST_NICK, identity::create())
        .command_timeout(COMMAND_TIMEOUT);
    let con = connect_with_retries(params).await;
    let cldbid = con
        .book_snapshot()
        .own_cldbid
        .expect("el enterview del guest trae su cldbid");
    (con, cldbid)
}

/// Cierre limpio de una conexión (best effort).
async fn close(con: &BedConnection) {
    let _ = con.disconnect().await;
}

/// cldbid propio del editor (Book primero, base de clientes como fallback).
async fn own_cldbid(api: &LiveServerApi) -> u32 {
    if let Some(cldbid) = api.connection().book_snapshot().own_cldbid {
        return cldbid;
    }
    api.client_db_find(&editor_nickname(), false)
        .await
        .expect("clientdbfind del propio editor")
        .first()
        .map(|c| c.cldbid)
        .expect("el editor está en la base de clientes")
}

/// cid del canal por defecto (para sacar al admin de los canales de prueba).
async fn default_cid(api: &LiveServerApi) -> u32 {
    api.channels()
        .await
        .expect("channels")
        .into_iter()
        .find(|c| c.props.flag_default == Some(true))
        .map(|c| c.cid)
        .expect("el fixture tiene canal por defecto")
}

/// Mueve al admin de vuelta al canal por defecto con `clientmove` vía exec
/// directo (el creador queda DENTRO del canal que crea — quirk real).
async fn move_self_to_default(api: &LiveServerApi, cid: u32) {
    let clid = api.connection().book_snapshot().own_clid;
    let cmd = CommandBuilder::new("clientmove")
        .arg("clid", clid)
        .arg("cid", cid);
    api.connection()
        .exec(&cmd)
        .await
        .unwrap_or_else(|e| panic!("clientmove del admin al canal por defecto: {e}"));
}

/// BARRE cualquier resto `[mcp-test] 31` (canales, grupos de server/canal y
/// — salvo `include_db_clients == false` — filas de la base de clientes). La
/// usan los tests AL EMPEZAR (idempotencia: un run previo fallido no
/// envenena este — nombres duplicados → 4865) y al final antes del escaneo
/// fresco. SIN filas de clientes cuando el guest de ESTE run ya está en la
/// base (su limpieza la hace el propio test). Devuelve lo borrado.
async fn sweep_mcp_test(api: &LiveServerApi, include_db_clients: bool) -> Vec<String> {
    let mut swept: Vec<String> = Vec::new();

    let channels = api.channels().await.expect("channels");
    for channel in channels.iter().filter(|c| c.name.contains(TEST)) {
        match api.delete_channel(channel.cid, true).await {
            Ok(()) => swept.push(format!("channel {} ({})", channel.cid, channel.name)),
            Err(e) => eprintln!(
                "[sweep] WARN: no se pudo barrir el canal {}: {e:?}",
                channel.cid
            ),
        }
    }
    let sgs = api.server_groups().await.expect("server_groups");
    for group in sgs.iter().filter(|g| g.name.contains(TEST)) {
        match api.delete_group(GroupKind::Server, group.id, true).await {
            Ok(()) => swept.push(format!("server group {} ({})", group.id, group.name)),
            Err(e) => eprintln!(
                "[sweep] WARN: no se pudo barrir el grupo {}: {e:?}",
                group.id
            ),
        }
    }
    let cgs = api.channel_groups().await.expect("channel_groups");
    for group in cgs.iter().filter(|g| g.name.contains(TEST)) {
        match api.delete_group(GroupKind::Channel, group.id, true).await {
            Ok(()) => swept.push(format!("channel group {} ({})", group.id, group.name)),
            Err(e) => eprintln!(
                "[sweep] WARN: no se pudo barrir el grupo de canal {}: {e:?}",
                group.id
            ),
        }
    }
    // Filas de clientes de prueba por el patrón de nickname (omitible: el
    // guest del run en curso ya está en la base y lo borra el propio test).
    if include_db_clients {
        match api.client_db_find(TEST, false).await {
            Ok(rows) => {
                for client in rows {
                    match api.client_db_delete(client.cldbid).await {
                        Ok(()) => {
                            swept
                                .push(format!("db client {} ({})", client.cldbid, client.nickname));
                        }
                        Err(e) => {
                            eprintln!("[sweep] WARN: no se pudo barrir {}: {e}", client.cldbid)
                        }
                    }
                }
            }
            // Sin filas: 1281 (observado).
            Err(ApiError::Server(TsError::Empty { .. })) => {}
            Err(e) => panic!("clientdbfind: {e}"),
        }
    }
    swept
}

/// Escaneo FRESCO post-limpieza: cero entidades `[mcp-test] 31` en canales,
/// grupos y base de clientes. Devuelve los restantes (vacío = limpio).
async fn leftovers(api: &LiveServerApi) -> Vec<String> {
    let mut dirty = Vec::new();
    for channel in api.channels().await.expect("channels") {
        if channel.name.contains(TEST) {
            dirty.push(format!("channel {} ({})", channel.cid, channel.name));
        }
    }
    for group in api.server_groups().await.expect("server_groups") {
        if group.name.contains(TEST) {
            dirty.push(format!("server group {} ({})", group.id, group.name));
        }
    }
    for group in api.channel_groups().await.expect("channel_groups") {
        if group.name.contains(TEST) {
            dirty.push(format!("channel group {} ({})", group.id, group.name));
        }
    }
    match api.client_db_find(TEST, false).await {
        Ok(rows) => {
            for client in rows {
                dirty.push(format!("db client {} ({})", client.cldbid, client.nickname));
            }
        }
        // Sin filas: 1281 (observado).
        Err(ApiError::Server(TsError::Empty { .. })) => {}
        Err(e) => panic!("clientdbfind: {e}"),
    }
    dirty
}

/// Borra TODAS las filas `[mcp-test]` del guest (run actual + restos de un
/// run previo fallido) y devuelve cuántas.
async fn delete_guest_rows(api: &LiveServerApi) -> usize {
    let rows = match api.client_db_find(GUEST_NICK, false).await {
        Ok(rows) => rows,
        Err(ApiError::Server(TsError::Empty { .. })) => Vec::new(),
        Err(e) => panic!("clientdbfind del guest: {e}"),
    };
    let total = rows.len();
    for client in rows {
        api.client_db_delete(client.cldbid)
            .await
            .unwrap_or_else(|e| panic!("clientdbdelete de {}: {e}", client.cldbid));
    }
    total
}

// ---------------------------------------------------------------------------
// (a) + (b) + (d): los dos comandos en vivo y la limpieza
// ---------------------------------------------------------------------------

/// `group_members` trae al admin CONECTADO y al guest DESCONECTADO (membresía
/// persistente en la base — la limitación del fake queda cubierta); grupo
/// vacío → `Ok(vec![])` (1281 tolerado, misma semántica que el fake).
/// `channel_group_assignments` trae la asignación (cid, cgid, cldbid) del
/// admin en el canal `[mcp-test]` (vía el fallback del Book: el comando real
/// responde 1281 SIEMPRE en TeaSpeak 1.5.6 — hallazgo live documentado en
/// `live.rs`). Cleanup completo + escaneo fresco a cero.
#[tokio::test]
async fn snapshot_live_s01_members_con_offline_y_assignments() {
    if requisitos().is_none() {
        return;
    }

    // 1. El GUEST primero (primera conexión de la IP: sin rechazo de clones)
    //    y luego se DESCONECTA: su membresía debe seguir visible.
    let (guest_con, guest_cldbid) = connect_guest().await;
    close(&guest_con).await;

    // 2. El admin conecta y barre restos previos SIN filas de clientes (el
    //    guest de ESTE run ya está en la base).
    let api = connect_admin().await;
    let swept = sweep_mcp_test(&api, false).await;
    if !swept.is_empty() {
        eprintln!("[s01] pre-sweep: {swept:?}");
    }
    let admin_cldbid = own_cldbid(&api).await;

    // 3. Grupo de servidor de prueba; SIN miembros aún → Ok(vec![]) (1281).
    //    Luego el admin (conectado) y el guest (DESCONECTADO desde el paso 1:
    //    membresía OFFLINE). TODO se ejecuta aquí, antes del cleanup.
    let sgid = api
        .create_group(GroupKind::Server, &format!("{TEST} grp"), Some(1))
        .await
        .expect("create_group de prueba");
    let empty = api
        .group_members(sgid)
        .await
        .expect("group_members de grupo vacío");
    api.set_server_group_member(sgid, admin_cldbid, true)
        .await
        .expect("servergroupaddclient del admin");
    api.set_server_group_member(sgid, guest_cldbid, true)
        .await
        .expect("servergroupaddclient del guest OFFLINE");
    let members = api
        .group_members(sgid)
        .await
        .expect("group_members tras add");

    // 4. Asignación de grupo de canal: canal de prueba + Channel Admin normal
    //    del fixture. El admin se MUEVE DENTRO del canal (hallazgo live: el
    //    Book sólo reporta el channel_group del canal donde está el cliente;
    //    es la fuente del fallback degradado — channelgroupclientlist SIEMPRE
    //    responde 1281 en TeaSpeak 1.5.6).
    let cid = api
        .create_channel(
            &format!("{TEST} ch"),
            None,
            &ChannelProps {
                flag_permanent: Some(true),
                ..ChannelProps::default()
            },
        )
        .await
        .expect("create_channel de prueba");
    move_self_to_default(&api, cid).await;
    let cgid = api
        .channel_groups()
        .await
        .expect("channel_groups")
        .iter()
        .find(|g| g.name == "Channel Admin" && g.type_ == Some(1))
        .map(|g| g.id)
        .expect("Channel Admin normal del fixture");
    api.set_channel_group_of_client(cgid, cid, admin_cldbid)
        .await
        .expect("setclientchannelgroup");
    // Asentamiento: que las notificaciones (moved/updated) actualicen el Book.
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let rows = api.channel_group_assignments().await;

    // 5. Cleanup ANTES de los asserts (patrón 1.3): sacar al admin, borrar
    //    canal y grupo, borrar la fila del guest, escaneo fresco.
    move_self_to_default(&api, default_cid(&api).await).await;
    let _ = api.delete_channel(cid, true).await;
    let _ = api.delete_group(GroupKind::Server, sgid, true).await;
    let guest_rows_deleted = delete_guest_rows(&api).await;
    let remaining = leftovers(&api).await;
    let rows = rows.expect("channel_group_assignments");
    close(api.connection()).await;

    // ---- asserts (con la conexión ya cerrada) ----
    assert!(
        empty.is_empty(),
        "grupo sin miembros → Ok(vec![]) (1281 tolerado): {empty:?}"
    );
    let mut expected = vec![admin_cldbid, guest_cldbid];
    expected.sort_unstable();
    let ids: Vec<u32> = members.iter().map(|c| c.cldbid).collect();
    assert_eq!(
        ids, expected,
        "servergroupclientlist trae al admin Y al guest OFFLINE: {members:?}"
    );
    eprintln!(
        "[s01] servergroupclientlist sgid={sgid} → cldbids={ids:?}: el guest {guest_cldbid} \
         está DESCONECTADO y aparece (membresía persistente; limitación del fake cubierta)"
    );
    let guest_ref = members
        .iter()
        .find(|c| c.cldbid == guest_cldbid)
        .expect("el offline está en la lista");
    assert_eq!(guest_ref.nickname, GUEST_NICK);
    assert!(guest_ref.uid.is_some(), "el listado trae uid");
    assert_eq!(guest_ref.clid, None, "offline: sin clid");

    let hit = rows
        .iter()
        .find(|a| a.cid == cid && a.cldbid == admin_cldbid)
        .expect("la asignación del admin en el canal de prueba");
    eprintln!(
        "[s01] channelgroupclientlist → vacío SIEMPRE en TeaSpeak 1.5.6 (1281); fallback del \
         Book: cid={} cgid={} cldbid={} (asignación de conectado); filas totales={}",
        hit.cid,
        hit.cgid,
        hit.cldbid,
        rows.len()
    );
    assert!(
        guest_rows_deleted >= 1,
        "la fila del guest se borró de la base de clientes"
    );
    assert!(
        remaining.is_empty(),
        "escaneo fresco: cero [mcp-test] restantes: {remaining:?}"
    );
    eprintln!(
        "[s01] cleanup scan FRESCO: canales+grupos+db sin ningún [mcp-test] 31 \
         (filas guest borradas: {guest_rows_deleted})"
    );
}

// ---------------------------------------------------------------------------
// (c): capture() end-to-end sobre el LiveServerApi REAL
// ---------------------------------------------------------------------------

/// `snapshot::capture()` sobre el server REAL funciona de punta a punta y el
/// JSON resultante contiene al miembro OFFLINE del grupo de prueba (el
/// snapshot cubre la base de clientes, no sólo los conectados).
#[tokio::test]
async fn snapshot_live_s02_capture_json_contiene_al_offline() {
    if requisitos().is_none() {
        return;
    }

    // Guest primero (clones co-IP), desconexión inmediata: OFFLINE.
    let (guest_con, guest_cldbid) = connect_guest().await;
    close(&guest_con).await;

    let api = connect_admin().await;
    let swept = sweep_mcp_test(&api, false).await;
    if !swept.is_empty() {
        eprintln!("[s02] pre-sweep: {swept:?}");
    }
    let admin_cldbid = own_cldbid(&api).await;

    // Grupo con el admin (conectado) y el guest (OFFLINE) dentro; se
    // ejecuta AHORA, antes del cleanup.
    let sgid = api
        .create_group(GroupKind::Server, &format!("{TEST} cap"), Some(1))
        .await
        .expect("create_group para capture");
    api.set_server_group_member(sgid, admin_cldbid, true)
        .await
        .expect("servergroupaddclient del admin");
    api.set_server_group_member(sgid, guest_cldbid, true)
        .await
        .expect("servergroupaddclient del guest OFFLINE");
    let members = api
        .group_members(sgid)
        .await
        .expect("group_members tras add");

    // CAPTURA end-to-end sobre la impl real (no el fake).
    let captured = capture(&api).await;

    // Cleanup y cierre ANTES de los asserts (patrón 1.3).
    let _ = api.delete_group(GroupKind::Server, sgid, true).await;
    let guest_rows_deleted = delete_guest_rows(&api).await;
    let remaining = leftovers(&api).await;
    close(api.connection()).await;

    // ---- asserts (con la conexión ya cerrada) ----
    let snap = captured.expect("capture() end-to-end sobre el server REAL");
    assert_eq!(snap.schema_version, Snapshot::SCHEMA_VERSION);
    let json = snap.to_json().expect("to_json del capture");

    let ids: Vec<u32> = members.iter().map(|c| c.cldbid).collect();
    assert!(
        ids.contains(&guest_cldbid) && ids.contains(&admin_cldbid),
        "grupo de prueba con admin + guest OFFLINE: {ids:?}"
    );
    eprintln!(
        "[s02] servergroupclientlist sgid={sgid} → cldbids={ids:?} (guest {guest_cldbid} OFFLINE \
         incluido)"
    );

    // El JSON del snapshot contiene al OFFLINE en los miembros del grupo.
    let value: serde_json::Value = serde_json::from_str(&json).expect("JSON válido");
    let group = value["server_groups"]
        .as_array()
        .expect("server_groups array")
        .iter()
        .find(|g| g["id"].as_u64() == Some(u64::from(sgid)))
        .expect("el grupo de prueba está en el snapshot");
    let member_ids: Vec<u64> = group["members"]
        .as_array()
        .expect("members array")
        .iter()
        .filter_map(|m| m["cldbid"].as_u64())
        .collect();
    assert!(
        member_ids.contains(&u64::from(guest_cldbid)),
        "el JSON del capture contiene al miembro OFFLINE {guest_cldbid}: {member_ids:?}"
    );
    assert!(
        member_ids.contains(&u64::from(admin_cldbid)),
        "el JSON del capture contiene al admin: {member_ids:?}"
    );
    eprintln!(
        "[s02] capture() JSON: server_groups sgid={sgid} members cldbids={member_ids:?} — \
         CONTIENE al OFFLINE {guest_cldbid} (s02 capture-contains-offline-member OK)"
    );

    assert!(
        guest_rows_deleted >= 1,
        "la fila del guest se borró de la base"
    );
    assert!(
        remaining.is_empty(),
        "escaneo fresco: cero [mcp-test] restantes: {remaining:?}"
    );
    eprintln!(
        "[s02] cleanup scan FRESCO: cero [mcp-test] 31 en canales+grupos+db \
         (filas guest borradas: {guest_rows_deleted})"
    );
}
