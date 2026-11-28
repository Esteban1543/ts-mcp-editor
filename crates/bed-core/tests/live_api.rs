//! Tests EN VIVO de `LiveServerApi` (tarea 2.2) contra el fixture local
//! (servicio `teaspeak` de compose.dev.yaml, TeaSpeak 1.5.6 en
//! `teaspeak:9987`), con el perfil `local` ENROLADO como admin en
//! `./.data/bot-edicion/` (identidad cifrada con age; la passphrase llega
//! en `BOT_EDICION_MASTER_KEY` vía env_file del compose).
//!
//! Ejecutar DENTRO del contenedor dev, desde la raíz del proyecto:
//!
//! ```text
//! docker compose -f compose.dev.yaml run --rm dev \
//!   cargo test -p bed-core --features live -- --test-threads=1
//! ```
//!
//! Disciplina del arnés (plan §6):
//! * Toda entidad creada lleva el prefijo `[mcp-test]`; al final un test de
//!   barrido verifica con listados FRESCOS que quedan cero.
//! * `--test-threads=1`: todos comparten el fixture y la identidad admin.
//! * Sin `BOT_EDICION_MASTER_KEY` los tests se SALTAN con motivo (patrón de
//!   1.6 `cli_live.rs`).
//! * La identidad admin es PRECIOSA: los tests jamás la imprimen, la
//!   reescriben ni consumen keys. El cliente desechable usa una identidad
//!   fresca en memoria y se borra de la DB del server (`clientdbdelete`).
//! * Recuperación si un run rompe el fixture (entidades `[mcp-test]`
//!   sobrantes): host → `scripts/ts-reset.sh`, re-enrolar
//!   `cargo run -p bot-edicion -- enroll --profile local --host teaspeak
//!   --port 9987` con `BOT_EDICION_PRIVILEGE_KEY` de
//!   `./.data/teaspeak/admin_token.txt`.
//!
//! # Hallazgos live que condicionan el orden
//!
//! * El fixture rechaza conexiones seguidas con `error id=530` (join rate
//!   limit) y clonas co-IP con `error id=521`: cada test conecta CON PAUSA y
//!   reintentos (patrón de 1.3 `connection_live.rs`).
//! * El GUEST entra ANTES que el admin (caps F/I: siendo la primera conexión
//!   de la IP no hay rechazo de clones; el admin entra después con su
//!   límite propio).
//! * TeaSpeak mueve al CREADOR dentro del canal que crea (quirk real, caps
//!   A/M): antes de `channeldelete force=0` hay que sacar al admin con
//!   `clientmove` al canal por defecto.
#![cfg(feature = "live")]

use std::collections::HashSet;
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
use bed_core::model::{ChannelProps, GroupKind, PermEntry, PermTarget, PermValue};

/// Dirección del fixture (servicio `teaspeak` de compose.dev.yaml).
const ADDRESS: &str = "teaspeak:9987";
/// Env con la passphrase age (env_file del compose).
const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
/// Env opcional que reubica el directorio de datos (igual que la CLI 1.6).
const DATA_DIR_ENV: &str = "BOT_EDICION_DATA_DIR";
/// Perfil enrolado como admin en el fixture local.
const PROFILE: &str = "local";
/// Prefijo de TODA entidad que crean estos tests (G5).
const TEST: &str = "[mcp-test] 22";
/// Apodo del EDITOR (D9; se lee el prefijo del profiles.toml real).
const DEFAULT_NICKNAME_PREFIX: &str = "Bot Edicion";

/// Plazo de comando (igual que 1.3).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
/// Pausa antes de conectar (asentamiento del conteo de clones por uid: la
/// MISMA identidad admin reconecta entre tests).
const CONNECT_SETTLE: Duration = Duration::from_secs(2);
/// Reintentos de conexión ante el 530/521 del fixture (patrón 1.3). La
/// ventana de clones co-IP del fixture llega a ~31 s (caps K2): 8 intentos
/// con pausas de 5 s la cubren.
const RETRY_ATTEMPTS: usize = 8;
const RETRY_PAUSE: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Helpers de entorno y conexión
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
            "SKIP: {MASTER_KEY_ENV} no está definida: los tests live del 2.2 necesitan \
             descifrar la identidad del perfil local (env_file del compose)"
        );
        return None;
    }
    Some(())
}

/// Directorio de datos del bot (env o `./.data/bot-edicion` desde la raíz
/// del workspace — el CWD de los tests es el PAQUETE, se ancla con
/// CARGO_MANIFEST_DIR).
fn data_dir() -> PathBuf {
    std::env::var_os(DATA_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.data/bot-edicion")
        })
}

/// Prefijo de nickname del perfil `local` leído del `profiles.toml` REAL
/// (bed-core no puede depender de toml ni de bot-edicion — es crate bin —:
/// escaneo mínimo de la línea `nickname_prefix = "…"`, con fallback al
/// default D9).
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

/// `BedConnection::connect` con reintentos (530/521 del fixture; la causa
/// no lleva material de identidad — higiene de 1.3/1.4).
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
/// Pausa previa: la misma identidad reconecta entre tests.
async fn connect_admin() -> LiveServerApi {
    tokio::time::sleep(CONNECT_SETTLE).await;
    let params = ConnectParams::new(ADDRESS, editor_nickname(), load_local_identity())
        .command_timeout(COMMAND_TIMEOUT);
    LiveServerApi::new(Arc::new(connect_with_retries(params).await))
}

/// Conecta un invitado desechable con identidad FRESCA en memoria
/// (patrón de 1.3/1.6: nunca la identidad admin).
async fn connect_guest(nickname: &str) -> BedConnection {
    let params =
        ConnectParams::new(ADDRESS, nickname, identity::create()).command_timeout(COMMAND_TIMEOUT);
    connect_with_retries(params).await
}

/// Cierre limpio de una conexión (best effort; el Drop del handle también
/// termina la tarea por ChannelClosed).
async fn close(con: &BedConnection) {
    let _ = con.disconnect().await;
}

/// cldbid propio del editor: primero desde el Book (enterview propio) y si
/// no, desde la base de clientes por nickname exacto.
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

/// Mueve al admin (el creador queda DENTRO del canal que crea — quirk real)
/// de vuelta al canal por defecto con `clientmove` vía `exec` directo
/// (mismo camino que usarán los probes de la Fase 4).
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

/// Entrada de permiso rápida para los lotes.
fn pe(name: &str, value: PermValue) -> PermEntry {
    PermEntry {
        name: name.to_owned(),
        id: None,
        value,
        negated: false,
        skip: false,
    }
}

/// Borra un canal de prueba ignorando el resultado (limpieza best-effort).
async fn cleanup_channel(api: &LiveServerApi, cid: u32) {
    let _ = api.delete_channel(cid, true).await;
}

/// Borra un grupo de prueba ignorando el resultado.
async fn cleanup_group(api: &LiveServerApi, kind: GroupKind, id: u32) {
    let _ = api.delete_group(kind, id, true).await;
}

/// BARRE cualquier resto `[mcp-test]` del server (canales, grupos, tokens y
/// — salvo `include_db_clients == false` — filas de la base de clientes).
/// La usan los tests de escritura AL EMPEZAR (idempotencia: un run previo
/// fallido no envenena este — el fixture rechaza nombres duplicados con
/// 4865 "Group name is already in use", hallazgo live) y el barrido final
/// (t12) antes del escaneo fresco. t05 la llama SIN filas de clientes: su
/// guest se conecta ANTES que el admin (límite de clones) y la limpieza de
/// su fila la hace el propio test. Devuelve lo borrado (evidencia).
async fn sweep_mcp_test(api: &LiveServerApi, include_db_clients: bool) -> Vec<String> {
    let mut swept: Vec<String> = Vec::new();

    let channels = api.channels().await.expect("channels");
    for channel in channels.iter().filter(|c| c.name.contains(TEST)) {
        // Hijos antes que padres (force=true también arrastra subárboles).
        let dirty = api.delete_channel(channel.cid, true).await;
        if dirty.is_ok() {
            swept.push(format!("channel {} ({})", channel.cid, channel.name));
        } else {
            eprintln!(
                "[sweep] WARN: no se pudo barrir el canal {}: {dirty:?}",
                channel.cid
            );
        }
    }
    let sgs = api.server_groups().await.expect("server_groups");
    for group in sgs.iter().filter(|g| g.name.contains(TEST)) {
        let dirty = api.delete_group(GroupKind::Server, group.id, true).await;
        if dirty.is_ok() {
            swept.push(format!("server group {} ({})", group.id, group.name));
        } else {
            eprintln!(
                "[sweep] WARN: no se pudo barrir el grupo {}: {dirty:?}",
                group.id
            );
        }
    }
    let cgs = api.channel_groups().await.expect("channel_groups");
    for group in cgs.iter().filter(|g| g.name.contains(TEST)) {
        let dirty = api.delete_group(GroupKind::Channel, group.id, true).await;
        if dirty.is_ok() {
            swept.push(format!("channel group {} ({})", group.id, group.name));
        } else {
            eprintln!(
                "[sweep] WARN: no se pudo barrir el grupo de canal {}: {dirty:?}",
                group.id
            );
        }
    }
    match api.tokens().await {
        Ok(tokens) => {
            for token in tokens.iter().filter(|t| t.description.contains(TEST)) {
                // El VALOR jamás se imprime: solo el resultado.
                match api.token_delete(&token.token).await {
                    Ok(()) => {
                        swept.push(format!("token ({})", token.description));
                    }
                    Err(e) => eprintln!("[sweep] WARN: no se pudo barrir un token: {e}"),
                }
            }
        }
        // Sin tokens: 1281 (observado).
        Err(ApiError::Server(TsError::Empty { .. })) => {}
        Err(e) => panic!("tokenlist: {e}"),
    }
    // Filas de clientes de prueba (por el patrón de nickname del arnés; los
    // probes de Fase 4 usarán uid — G4). Omitible: t05 limpia las suyas.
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

// ---------------------------------------------------------------------------
// Lecturas
// ---------------------------------------------------------------------------

/// `channels()`: el canal por defecto existe, es raíz y el árbol es válido
/// (todo padre referenciado existe). Fuente: Book del fork (caps A: no hay
/// `channellist` de cliente).
#[tokio::test]
async fn t01_channels_canal_por_defecto_y_arbol() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;
    let channels = api.channels().await.expect("channels");
    close(api.connection()).await;

    assert!(!channels.is_empty(), "el fixture tiene canales");
    let default = channels
        .iter()
        .find(|c| c.props.flag_default == Some(true))
        .expect("hay un canal por defecto");
    assert_eq!(default.parent, None, "el canal por defecto es raíz");
    assert!(!default.name.is_empty());

    // Árbol válido: todo padre referenciado existe y sin ciclos triviales.
    let cids: HashSet<u32> = channels.iter().map(|c| c.cid).collect();
    for channel in &channels {
        if let Some(parent) = channel.parent {
            assert!(
                cids.contains(&parent),
                "el padre {parent} de cid {} existe",
                channel.cid
            );
            assert_ne!(parent, channel.cid, "nadie es su propio padre");
        }
    }
    eprintln!(
        "[t01] canales={} (por defecto cid={} {:?})",
        channels.len(),
        default.cid,
        default.name
    );
}

/// `channel_groups()` + `server_groups()`: listados frescos por comando
/// explícito; el fixture trae ≥3 grupos de canal y ≥6 de servidor,
/// incluido Server Admin (caps A/B).
#[tokio::test]
async fn t02_groups_listados_del_fixture() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;
    let sgs = api.server_groups().await.expect("server_groups");
    let cgs = api.channel_groups().await.expect("channel_groups");
    close(api.connection()).await;

    assert!(
        sgs.len() >= 6,
        "el fixture trae ≥6 grupos de servidor: {sgs:?}"
    );
    assert!(
        sgs.iter().any(|g| g.name == "Server Admin"),
        "incluye Server Admin: {sgs:?}"
    );
    assert!(
        cgs.len() >= 3,
        "el fixture trae ≥3 grupos de canal: {cgs:?}"
    );
    assert!(
        cgs.iter().any(|g| g.name == "Channel Admin"),
        "incluye Channel Admin: {cgs:?}"
    );
    assert!(
        cgs.iter().any(|g| g.name == "Guest" && g.type_ == Some(1)),
        "incluye Guest normal: {cgs:?}"
    );
    eprintln!(
        "[t02] server_groups={} channel_groups={}",
        sgs.len(),
        cgs.len()
    );
}

// ---------------------------------------------------------------------------
// Canales: create/edit/move/delete
// ---------------------------------------------------------------------------

/// Ciclo completo de canales: crear raíz+sub, editar, mover el sub bajo la
/// raíz, sacar al admin (quirk del creador), borrar hijo primero y raíz
/// después (caps A). Las lecturas intermedias validan el snapshot del Book
/// refrescado tras cada exec.
#[tokio::test]
async fn t03_channel_create_edit_move_delete() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;
    // Idempotencia: barrir restos de un run previo (nombres duplicados →
    // 4865 en el fixture).
    let swept = sweep_mcp_test(&api, true).await;
    if !swept.is_empty() {
        eprintln!("[t03] pre-sweep: {swept:?}");
    }

    let root = api
        .create_channel(
            TEST,
            None,
            &ChannelProps {
                flag_permanent: Some(true),
                topic: Some(format!("{TEST} topic")),
                ..ChannelProps::default()
            },
        )
        .await
        .expect("create raíz");
    let child = api
        .create_channel(
            &format!("{TEST} child"),
            None, // nace en raíz, se mueve bajo el padre (flujo de caps A)
            &ChannelProps {
                flag_permanent: Some(true),
                ..ChannelProps::default()
            },
        )
        .await
        .expect("create hijo");
    assert!(root > 0 && child > 0 && root != child);

    // El snapshot del Book ya ve ambos (refresco post-exec).
    let channels_after_create = api.channels().await.expect("channels tras create");

    // Editar la raíz (topic) y verlo en la vista.
    api.edit_channel(
        root,
        &ChannelProps {
            topic: Some(format!("{TEST} topic editado")),
            ..ChannelProps::default()
        },
    )
    .await
    .expect("edit raíz");
    let channels_after_edit = api.channels().await.expect("channels tras edit");

    // Mover el hijo bajo la raíz (channelmove) y verlo.
    api.move_channel(child, Some(root), None)
        .await
        .expect("move hijo");
    let channels_after_move = api.channels().await.expect("channels tras move");

    // El admin (creador) quedó DENTRO del hijo (quirk): sacarlo antes de
    // borrar sin force.
    let default = default_cid(&api).await;
    move_self_to_default(&api, default).await;

    // Borrar hijo primero y raíz después, SIN force (vacíos).
    let delete_child = api.delete_channel(child, false).await;
    let delete_root = api.delete_channel(root, false).await;
    let channels_after_delete = api.channels().await.expect("channels tras delete");
    // Limpieza y cierre ANTES de los asserts (patrón de 1.3): un assert
    // fallido no deja la conexión viva contando como clon para el siguiente
    // test.
    close(api.connection()).await;

    // ---- asserts (con la conexión ya cerrada) ----
    assert!(root > 0 && child > 0 && root != child);
    assert!(
        channels_after_create
            .iter()
            .any(|c| c.cid == root && c.name == TEST),
        "la raíz está en la vista"
    );
    assert!(
        channels_after_create
            .iter()
            .any(|c| c.cid == child && c.parent.is_none()),
        "el hijo nace en raíz"
    );
    let expected_topic = format!("{TEST} topic editado");
    assert_eq!(
        channels_after_edit
            .iter()
            .find(|c| c.cid == root)
            .expect("raíz")
            .props
            .topic
            .as_deref(),
        Some(expected_topic.as_str()),
        "notifychanneledited actualizó el Book"
    );
    assert_eq!(
        channels_after_move
            .iter()
            .find(|c| c.cid == child)
            .expect("hijo")
            .parent,
        Some(root),
        "notifychannelmoved actualizó el Book"
    );
    delete_child.expect("delete hijo sin force");
    delete_root.expect("delete raíz sin force");
    assert!(
        !channels_after_delete
            .iter()
            .any(|c| c.cid == child || c.cid == root),
        "ambos canales fuera"
    );
    eprintln!("[t03] root={root} child={child} ok");
}

// ---------------------------------------------------------------------------
// Grupos + permisos en lote
// ---------------------------------------------------------------------------

/// `create_group` → `set_permissions` LOTE de 10 (5 exclusivos TeaSpeak + 5
/// normales, bool/int mezclados, exactamente el lote de caps B) → lectura
/// de vuelta con los 10 → `remove_permissions` en lote → lectura vacía →
/// rename + copy → delete (caps B/H).
#[tokio::test]
async fn t04_group_lotes_de_permisos() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;
    let name = format!("{TEST}grp");
    // Idempotencia: barrir restos de un run previo (nombres duplicados →
    // 4865 en el fixture).
    let swept = sweep_mcp_test(&api, true).await;
    if !swept.is_empty() {
        eprintln!("[t04] pre-sweep: {swept:?}");
    }

    let sgid = api
        .create_group(GroupKind::Server, &name, Some(1))
        .await
        .expect("create_group");
    let target = PermTarget::ServerGroup { sgid };

    // Lote de 10: 5 exclusivos de TeaSpeak (caps H) + 5 normales (caps B).
    let batch = vec![
        pe("b_client_music_create_temporary", PermValue::Bool(true)),
        pe("b_playlist_create", PermValue::Bool(true)),
        pe("b_video_screen", PermValue::Bool(true)),
        pe("i_client_max_channels", PermValue::Int(10)),
        pe("b_client_query_create", PermValue::Bool(true)),
        pe("b_channel_create_temporary", PermValue::Bool(true)),
        pe("b_channel_create_permanent", PermValue::Bool(true)),
        pe("i_channel_needed_join_power", PermValue::Int(10)),
        pe("i_client_talk_power", PermValue::Int(25)),
        pe("b_client_is_priority_speaker", PermValue::Bool(true)),
    ];
    api.set_permissions(&target, &batch)
        .await
        .expect("set_permissions lote de 10");

    // Lectura de vuelta: los 10 presentes (más el b_group_is_permanent
    // automático del type=1 — quirk del server).
    let stored_after_set = api
        .permissions(&target)
        .await
        .expect("permissions tras lote");

    // Borrado EN LOTE de los 10: queda solo el automático.
    let names: Vec<String> = batch.iter().map(|e| e.name.clone()).collect();
    api.remove_permissions(&target, &names)
        .await
        .expect("remove_permissions lote");
    let stored_after_remove = api
        .permissions(&target)
        .await
        .expect("permissions tras remove");

    // rename + copy (la copia hereda lo que QUEDA del original: solo el
    // automático, porque ya quitamos el lote — igual valida la herencia).
    let renamed = format!("{name} renamed");
    api.rename_group(GroupKind::Server, sgid, &renamed)
        .await
        .expect("rename_group");
    let sgs_after_rename = api
        .server_groups()
        .await
        .expect("server_groups tras rename");

    let copy = api
        .copy_group(GroupKind::Server, sgid, &format!("{name} copy"), None)
        .await
        .expect("copy_group");
    let copied = api
        .permissions(&PermTarget::ServerGroup { sgid: copy })
        .await
        .expect("perms de la copia");

    // Limpieza y cierre ANTES de los asserts (patrón de 1.3).
    cleanup_group(&api, GroupKind::Server, copy).await;
    cleanup_group(&api, GroupKind::Server, sgid).await;
    let sgs_after_delete = api
        .server_groups()
        .await
        .expect("server_groups tras delete");
    close(api.connection()).await;

    // ---- asserts (con la conexión ya cerrada) ----
    for entry in &batch {
        let found = stored_after_set
            .iter()
            .find(|p| p.name == entry.name)
            .unwrap_or_else(|| panic!("falta {} en {stored_after_set:?}", entry.name));
        assert_eq!(found.value, entry.value, "{} con su valor", entry.name);
    }
    assert_eq!(
        stored_after_set.len(),
        batch.len() + 1,
        "+ b_group_is_permanent automático: {stored_after_set:?}"
    );
    assert!(
        stored_after_set
            .iter()
            .any(|p| p.name == "b_group_is_permanent"),
        "quirk type=1"
    );
    assert!(
        stored_after_remove
            .iter()
            .all(|p| p.name == "b_group_is_permanent"),
        "los 10 fuera (queda el automático): {stored_after_remove:?}"
    );
    assert!(
        sgs_after_rename
            .iter()
            .any(|g| g.id == sgid && g.name == renamed),
        "renombrado en el listado"
    );
    assert!(
        copied.iter().any(|p| p.name == "b_group_is_permanent"),
        "la copia hereda los permisos del origen: {copied:?}"
    );
    assert!(
        !sgs_after_delete
            .iter()
            .any(|g| g.id == sgid || g.id == copy),
        "ambos grupos fuera"
    );
    eprintln!("[t04] sgid={sgid} copy={copy} lote 10 ok");
}

// ---------------------------------------------------------------------------
// Clientes: membresías y grupo de canal
// ---------------------------------------------------------------------------

/// Guest desechable (identidad fresca, ANTES que el admin por el límite de
/// clones): `set_server_group_member` add/remove sobre su cldbid;
/// `set_channel_group_of_client` sobre un canal `[mcp-test]` (el admin está
/// dentro por el quirk del creador); limpieza total con `client_db_delete`.
#[tokio::test]
async fn t05_client_ops_membresias() {
    if requisitos().is_none() {
        return;
    }
    // 1. El GUEST primero (caps F/I: sin rechazo de clones siendo la
    //    primera conexión de la IP).
    let guest_nick = format!("{TEST} guest");
    let guest = connect_guest(&guest_nick).await;
    close(&guest).await;

    // 2. El admin localiza su cldbid en la base y barre restos previos
    //    (idempotencia del arnés; SIN filas de clientes: el guest de ESTE
    //    run ya está en la base y su limpieza la hace el test).
    let api = connect_admin().await;
    let swept = sweep_mcp_test(&api, false).await;
    if !swept.is_empty() {
        eprintln!("[t05] pre-sweep: {swept:?}");
    }
    let found = api
        .client_db_find(&guest_nick, false)
        .await
        .expect("clientdbfind del guest");
    let guest_cldbids: Vec<u32> = found.iter().map(|c| c.cldbid).collect();
    let guest_cldbid = guest_cldbids.first().copied();

    // 3. add/remove de membresía en un grupo [mcp-test].
    let sgid = api
        .create_group(GroupKind::Server, &format!("{TEST}member"), Some(1))
        .await
        .expect("create_group para membresía");
    let member_add = match guest_cldbid {
        Some(cldbid) => Some(api.set_server_group_member(sgid, cldbid, true).await),
        None => None,
    };
    let member_remove = match guest_cldbid {
        Some(cldbid) => Some(api.set_server_group_member(sgid, cldbid, false).await),
        None => None,
    };

    // 4. setclientchannelgroup en un canal [mcp-test] (el admin está dentro
    //    como creador; el target es el propio admin, flujo de caps A).
    let cid = api
        .create_channel(
            &format!("{TEST} cgrp"),
            None,
            &ChannelProps {
                flag_permanent: Some(true),
                ..ChannelProps::default()
            },
        )
        .await
        .expect("create canal para channel group");
    let admin_cldbid = own_cldbid(&api).await;
    let cgs = api.channel_groups().await.expect("channel_groups");
    let cgid = cgs
        .iter()
        .find(|g| g.name == "Channel Admin" && g.type_ == Some(1))
        .map(|g| g.id)
        .expect("Channel Admin normal del fixture");
    let channel_group_assign = api
        .set_channel_group_of_client(cgid, cid, admin_cldbid)
        .await;

    // 5. Limpieza: canal, grupo y filas del guest en la DB (todas las que
    //    encuentre el patrón, por si un run previo fallido dejó alguna).
    cleanup_channel(&api, cid).await;
    cleanup_group(&api, GroupKind::Server, sgid).await;
    for cldbid in &guest_cldbids {
        api.client_db_delete(*cldbid)
            .await
            .unwrap_or_else(|e| panic!("clientdbdelete de {cldbid}: {e}"));
    }
    let gone = api.client_db_find(&guest_nick, false).await;
    close(api.connection()).await;

    // ---- asserts (con la conexión ya cerrada) ----
    assert!(
        !guest_cldbids.is_empty(),
        "el guest quedó en la base de clientes"
    );
    let guest_cldbid = guest_cldbid.expect("chequeado arriba");
    member_add
        .expect("opción presente")
        .expect("servergroupaddclient");
    member_remove
        .expect("opción presente")
        .expect("servergroupdelclient");
    channel_group_assign.expect("setclientchannelgroup");
    assert!(
        matches!(gone, Err(ApiError::Server(TsError::Empty { .. }))),
        "la fila del guest desapareció de la base: {gone:?}"
    );
    eprintln!("[t05] guest cldbid={guest_cldbid} membresías y channel group ok");
}

// ---------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------

/// `token_create` (privilegekeyadd TS3) → `tokens()` la lista →
/// `token_delete` → lista vacía (caps E). El VALOR de la key jamás se
/// imprime.
#[tokio::test]
async fn t06_tokens_create_list_delete() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;
    let sgid = api
        .create_group(GroupKind::Server, &format!("{TEST}tok"), Some(1))
        .await
        .expect("create_group para el token");
    let description = format!("{TEST} token");

    let token = api
        .token_create(GroupKind::Server, sgid, &description)
        .await
        .expect("token_create (privilegekeyadd TS3)");
    let tokens_after_create = api.tokens().await.expect("tokens tras create");

    api.token_delete(&token).await.expect("token_delete");
    let after = api.tokens().await;
    let remaining = match after {
        Ok(list) => list.iter().filter(|t| t.token == token).count(),
        // Sin más tokens: el server responde 1281 (observado en caps E).
        Err(ApiError::Server(TsError::Empty { .. })) => 0,
        Err(e) => panic!("tokenlist tras delete: {e}"),
    };

    // Limpieza y cierre ANTES de los asserts (patrón de 1.3).
    cleanup_group(&api, GroupKind::Server, sgid).await;
    close(api.connection()).await;

    // ---- asserts (con la conexión ya cerrada; el VALOR jamás se imprime) ----
    assert!(!token.is_empty(), "el server devolvió el valor de la key");
    let listed = tokens_after_create
        .iter()
        .find(|t| t.token == token)
        .unwrap_or_else(|| panic!("la key nueva está en tokenlist ({description})"));
    assert_eq!(listed.description, description);
    assert_eq!(listed.kind, GroupKind::Server);
    assert!(listed.created.is_some(), "token_created presente");
    // Quirk real (caps E): tokenlist reporta token_id1=0 aunque la key apunte
    // a un grupo — el destino NO es legible en TeaSpeak 1.5.6.
    assert_eq!(listed.group_id, 0, "quirk token_id1=0 del fixture");
    assert_eq!(remaining, 0, "la key consumida ya no se lista");
    eprintln!("[t06] token creado, listado y borrado (valor redacted)");
}

// ---------------------------------------------------------------------------
// Catálogo y permoverview
// ---------------------------------------------------------------------------

/// `permission_list()`: 359 permisos en TeaSpeak 1.5.6 (caps D), con ids y
/// nombres normalizados (sin U+0332 del modo ts3).
#[tokio::test]
async fn t07_permission_list_359() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;
    let list = api.permission_list().await.expect("permissionlist");
    close(api.connection()).await;

    assert_eq!(list.len(), 359, "TeaSpeak 1.5.6 trae 359 permisos (caps D)");
    let bct = list
        .iter()
        .find(|p| p.name == "b_channel_create_temporary")
        .expect("b_channel_create_temporary");
    assert_eq!(bct.id, 92, "id real del fixture");
    assert!(
        list.iter().all(|p| !p.name.contains('\u{332}')),
        "nombres normalizados"
    );
    assert!(
        list.iter().any(|p| p.name == "b_playlist_create"),
        "exclusivo TeaSpeak presente"
    );
    assert!(
        list.iter().filter(|p| p.desc.is_some()).count() > 300,
        "la mayoría trae descripción"
    );
    eprintln!("[t07] permissionlist: {} permisos", list.len());
}

/// `perm_overview` sobre el propio admin y un permiso que tiene
/// (`b_channel_create_temporary`): filas por capa con nombre resuelto
/// (caps D). El server devuelve TODA la pila (quirk) y la capa reduce al
/// permiso pedido.
#[tokio::test]
async fn t08_perm_overview_del_admin() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;
    let cldbid = own_cldbid(&api).await;
    let cid = default_cid(&api).await;
    let rows = api
        .perm_overview(cldbid, cid, "b_channel_create_temporary")
        .await
        .expect("perm_overview");
    close(api.connection()).await;

    assert!(!rows.is_empty(), "el admin tiene el permiso en alguna capa");
    assert!(
        rows.iter()
            .all(|r| r.permname.as_deref() == Some("b_channel_create_temporary")),
        "todas las filas son del permiso pedido: {rows:?}"
    );
    assert!(
        rows.iter().any(|r| r.t == 0),
        "hay capa de grupo de servidor (t=0, Server Admin): {rows:?}"
    );
    assert!(
        rows.iter().all(|r| r.p == 92 || r.p == 92 | 0x8000),
        "permid 92 (con o sin grant)"
    );
    eprintln!("[t08] perm_overview: {} filas (capas {:?})", rows.len(), {
        let mut ts: Vec<u32> = rows.iter().map(|r| r.t).collect();
        ts.sort_unstable();
        ts.dedup();
        ts
    });
}

// ---------------------------------------------------------------------------
// server_info + server_edit
// ---------------------------------------------------------------------------

/// `server_info()` compone `version` + Book; `server_edit` reescribe
/// `virtualserver_welcomemessage` CON SU MISMO VALOR (idempotente, no
/// cambia el fixture — caps G).
#[tokio::test]
async fn t09_server_info_y_edit_mismo_valor() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;
    let info = api.server_info().await.expect("server_info");
    assert!(
        info.version.starts_with("1.5"),
        "versión del fixture: {:?}",
        info.version
    );
    assert!(!info.platform.is_empty(), "plataforma presente");
    assert!(!info.name.is_empty(), "virtualserver_name del Book");
    assert!(!info.welcome.is_empty(), "welcomemessage del Book");
    for key in [
        "virtualserver_name",
        "virtualserver_welcomemessage",
        "virtualserver_clientsonline",
        "virtualserver_channelsonline",
        "virtualserver_default_servergroup",
    ] {
        assert!(
            info.properties.contains_key(key),
            "falta {key} en properties"
        );
    }
    assert!(
        info.properties["virtualserver_clientsonline"]
            .parse::<u32>()
            .unwrap()
            >= 1
    );

    // Reescritura del MISMO valor (idempotente; caps G lo verificó vivo).
    let mut props = std::collections::BTreeMap::new();
    props.insert(
        "virtualserver_welcomemessage".to_owned(),
        info.welcome.clone(),
    );
    api.server_edit(&props)
        .await
        .expect("server_edit mismo valor");

    // Y sigue legible igual (composición idéntica).
    let after = api.server_info().await.expect("server_info tras edit");
    close(api.connection()).await;
    assert_eq!(after.welcome, info.welcome, "el welcomemessage no cambió");
    eprintln!("[t09] server_info ok (server {:?})", info.version);
}

// ---------------------------------------------------------------------------
// clients() + base de clientes + errores reales
// ---------------------------------------------------------------------------

/// `clients()` contiene al propio editor con sus grupos (vista del Book);
/// `client_db_find` por nickname y por uid resuelve su cldbid (caps F).
#[tokio::test]
async fn t10_clients_y_own_editor() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;
    let clients = api.clients().await.expect("clients");
    let nick = editor_nickname();
    let own = clients
        .iter()
        .find(|c| c.nickname == nick)
        .unwrap_or_else(|| panic!("el editor está conectado y visible: {clients:?}"));
    assert!(own.clid.is_some(), "clid presente");
    assert!(
        own.uid.as_deref().is_some_and(|u| !u.is_empty()),
        "uid presente"
    );
    assert!(
        own.server_groups.contains(&9),
        "el perfil local es Server Admin (sgid 9): {:?}",
        own.server_groups
    );

    let by_nick = api
        .client_db_find(&nick, false)
        .await
        .expect("clientdbfind por nickname");
    assert!(
        by_nick.iter().any(|c| c.cldbid == own.cldbid),
        "mismo cldbid por nickname"
    );
    let uid = own.uid.clone().expect("uid");
    let by_uid = api
        .client_db_find(&uid, true)
        .await
        .expect("clientdbfind -uid");
    assert!(
        by_uid.iter().any(|c| c.cldbid == own.cldbid),
        "mismo cldbid por uid"
    );

    let cldbid = own.cldbid;
    close(api.connection()).await;
    eprintln!(
        "[t10] editor cldbid={cldbid} clid={:?} grupos={:?}",
        own.clid, own.server_groups
    );
}

/// Errores reales del server propagados como `ApiError::Server`: nickname
/// inexistente (1281) y id de grupo inexistente (el id que emita el server
/// real se imprime como evidencia).
#[tokio::test]
async fn t11_errores_reales_propagan() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;

    // Nickname inexistente: 1281 (caps F).
    let missing = api.client_db_find(&format!("{TEST} nadie"), false).await;
    assert!(
        matches!(&missing, Err(ApiError::Server(TsError::Empty { .. }))),
        "1281 del server real: {missing:?}"
    );

    // sgid inexistente en una escritura: el error REAL del server sube tal
    // cual (id observado en la ejecución, se imprime como evidencia).
    let bad_group = api
        .rename_group(GroupKind::Server, 999_999, &format!("{TEST} nunca"))
        .await
        .expect_err("rename de grupo inexistente debe fallar");
    let rendered = bad_group.to_string();
    assert!(
        matches!(bad_group, ApiError::Server(_)),
        "el error del server real llega como Server: {rendered}"
    );
    assert!(!rendered.contains(TEST), "no se crea entidad alguna");

    close(api.connection()).await;
    eprintln!("[t11] rename sgid=999999 → {rendered}");
}

// ---------------------------------------------------------------------------
// Barrido final (limpieza)
// ---------------------------------------------------------------------------

/// Barrido final: primero BARRE cualquier resto `[mcp-test]` (de este run o
/// de uno previo que falló a mitad — el arnés se autocura), y después
/// verifica con listados FRESCOS que quedan CERO. La evidencia (qué barrió
/// y el escaneo final) se imprime a stderr.
#[tokio::test]
async fn t12_limpieza_cero_mcp_test() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;

    // ---- pasada 1: barrido de restos ----
    let swept = sweep_mcp_test(&api, true).await;
    if swept.is_empty() {
        eprintln!("[t12] barrido: nada que borrar (los tests se limpiaron solos)");
    } else {
        eprintln!("[t12] barrido (restos de runs previos o fallos): {swept:?}");
    }

    // ---- pasada 2: listados FRESCOS → cero [mcp-test] ----
    let channels = api.channels().await.expect("channels");
    let sgs = api.server_groups().await.expect("server_groups");
    let cgs = api.channel_groups().await.expect("channel_groups");
    let tokens = match api.tokens().await {
        Ok(list) => list,
        Err(ApiError::Server(TsError::Empty { .. })) => Vec::new(),
        Err(e) => panic!("tokenlist: {e}"),
    };
    let db = match api.client_db_find(TEST, false).await {
        Ok(rows) => rows,
        Err(ApiError::Server(TsError::Empty { .. })) => Vec::new(),
        Err(e) => panic!("clientdbfind: {e}"),
    };
    close(api.connection()).await;

    let dirty_channels: Vec<&str> = channels
        .iter()
        .map(|c| c.name.as_str())
        .filter(|n| n.contains(TEST))
        .collect();
    let dirty_sgs: Vec<&str> = sgs
        .iter()
        .map(|g| g.name.as_str())
        .filter(|n| n.contains(TEST))
        .collect();
    let dirty_cgs: Vec<&str> = cgs
        .iter()
        .map(|g| g.name.as_str())
        .filter(|n| n.contains(TEST))
        .collect();
    let dirty_tokens: Vec<&str> = tokens
        .iter()
        .map(|t| t.description.as_str())
        .filter(|d| d.contains(TEST))
        .collect();
    let dirty_db: Vec<&str> = db
        .iter()
        .map(|c| c.nickname.as_str())
        .filter(|n| n.contains(TEST))
        .collect();

    eprintln!(
        "[t12] cleanup scan FRESCO: canales={} (sucios {:?}) server_groups={} (sucios {:?}) \
         channel_groups={} (sucios {:?}) tokens={} (sucios {:?}) db_clients={} (sucios {:?})",
        channels.len(),
        dirty_channels,
        sgs.len(),
        dirty_sgs,
        cgs.len(),
        dirty_cgs,
        tokens.len(),
        dirty_tokens,
        db.len(),
        dirty_db
    );

    assert!(
        dirty_channels.is_empty(),
        "canales [mcp-test] restantes: {dirty_channels:?}"
    );
    assert!(
        dirty_sgs.is_empty(),
        "server groups [mcp-test] restantes: {dirty_sgs:?}"
    );
    assert!(
        dirty_cgs.is_empty(),
        "channel groups [mcp-test] restantes: {dirty_cgs:?}"
    );
    assert!(
        dirty_tokens.is_empty(),
        "tokens [mcp-test] restantes: {dirty_tokens:?}"
    );
    assert!(
        dirty_db.is_empty(),
        "clientes [mcp-test] restantes en la DB: {dirty_db:?}"
    );
}
