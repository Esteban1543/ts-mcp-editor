//! Tests EN VIVO de las acciones de probe (tarea 4.2) contra el fixture
//! local (`teaspeak:9987`, perfil `local` enrolado), siguiendo el arnés de
//! `probe_live.rs` (4.1): admin `GuardedApi` en `test_mode` (G5), probes con
//! identidad desechable y limpieza garantizada, todo `[mcp-test]`.
//!
//! ```text
//! docker compose -f dev.compose.yml run --rm dev \
//!   cargo test -p bed-core --features live -- --test-threads=1 probe_actions_live
//! ```
//!
//! El VALOR central aquí es el par Denied → Allowed de LA MISMA acción
//! (t02): la probe invitada no puede `channelcreate` (2568,
//! `failed_permid=83` = `i_channel_max_depth`, caps I) y tras asignarle un
//! grupo `[mcp-test]` con `b_channel_create_temporary` +
//! `i_channel_max_depth` la MISMA acción pasa. Ambos veredictos se imprimen
//! como evidencia (`eprintln`).
//!
//! El "hablar" y "pedir talk power" SE CALCULAN (`Computed`), no se
//! intentan: sin audio en el fixture.
//!
//! Sin `BOT_EDICION_MASTER_KEY` los tests se SALTAN con motivo.
#![cfg(feature = "live")]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bed_conn::connection::ConnectParams;
use bed_conn::identity::{self, Identity};
use bed_conn::secrets::AgeFileStore;

use bed_core::api::ServerApi;
use bed_core::guards::{GuardConfig, GuardedApi};
use bed_core::live::LiveServerApi;
use bed_core::model::{ChannelProps, GroupKind, PermEntry, PermTarget, PermValue};
use bed_core::probe::actions::{self, ActionCtx, ProbeAction, ProbeOutcome, max_group_perm};
use bed_core::probe::{Probe, ProbeManager, ProbeParams};
use bed_core::resolve::{ChannelRef, resolve_channel};

/// Dirección del fixture (servicio `teaspeak` de dev.compose.yml).
const ADDRESS: &str = "teaspeak:9987";
/// Env con la passphrase age (env_file del compose).
const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
/// Env opcional que reubica el directorio de datos (igual que la CLI 1.6).
const DATA_DIR_ENV: &str = "BOT_EDICION_DATA_DIR";
/// Perfil enrolado como admin en el fixture local.
const PROFILE: &str = "local";
/// Prefijo de TODA entidad que crean estos tests (G5) — distinto del de 4.1.
const TEST: &str = "[mcp-test] 42";
/// Prefijo del nickname de los probes de este arnés.
const PROBE_PREFIX: &str = "[mcp-test]";
/// Apodo del EDITOR (D9; prefijo real leído del profiles.toml).
const DEFAULT_NICKNAME_PREFIX: &str = "Bot Edicion";
/// Grupo protegido real del fixture (Server Admin, sgid 9) para el G4.
const PROTECTED_SGID: u32 = 9;

/// Plazo de comando (igual que 1.3).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
/// Grupo Guest NORMAL del fixture (sgid 11): la preparación de 4.1 subió
/// `i_client_max_clones_ip` a 10 y ESE valor QUEDA PERSISTIDO en el fixture
/// (ver `preparar_limite_clones_guest`, idempotente).
const GUEST_SGID: u32 = 11;
const GUEST_CLONE_LIMIT: i64 = 10;
/// Pausa antes de conectar el admin (asentamiento de clones del server).
const CONNECT_SETTLE: Duration = Duration::from_secs(2);
/// Reintentos de conexión del admin ante 530/521 (patrón 1.3).
const RETRY_ATTEMPTS: usize = 8;
const RETRY_PAUSE: Duration = Duration::from_secs(5);

/// Permisos del grupo de prueba de t02: crear temporales + profundidad
/// suficiente (la cadena de chequeos del server falla ANTES en
/// `i_channel_max_depth`=83 sin él — caps I). Además modify/delete power:
/// la probe creadora NO queda como Channel Admin en el canal creado (se
/// queda Guest fuera de él — live), así que edit/delete del canal propio
/// exigen los poderes en el grupo para pasar de forma determinista.
const GRP_PERMS: &[(&str, i64)] = &[
    ("b_channel_create_temporary", 1),
    ("i_channel_max_depth", 2),
    ("i_channel_modify_power", 75),
    ("i_channel_delete_power", 75),
    // NOTA (live): valores > 75 NO son otorgables por la admin (grant
    // i_permission_modify_power=75 → 2568/failed_permid=197), y el canal
    // nace con i_channel_needed_delete_power = poder del creador (75) — por
    // eso el primer delete falló (75 vs 75; la comparación de delete es
    // estricta a diferencia de la de modify). El arnés BAJA el needed del
    // canal a 0 tras crearlo (ver t02) para que la probe pruebe el poder de
    // SU grupo.
];

// ---------------------------------------------------------------------------
// Helpers de entorno, identidad y conexión (replicado inline de la CLI 1.6 /
// probe_live.rs: bed-core no puede depender del crate bin).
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
            "SKIP: {MASTER_KEY_ENV} no está definida: los tests live de acciones de probe \
             necesitan descifrar la identidad del perfil local (env_file del compose)"
        );
        return None;
    }
    Some(())
}

/// Directorio de datos del bot (env o `./.data/bot-edicion`).
fn data_dir() -> PathBuf {
    std::env::var_os(DATA_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.data/bot-edicion")
        })
}

/// Prefijo de nickname del perfil `local` leído del `profiles.toml` REAL.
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
/// NUNCA imprime el material.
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
async fn connect_with_retries(params: ConnectParams) -> bed_conn::connection::BedConnection {
    let mut last = String::from("sin intentos");
    for attempt in 1..=RETRY_ATTEMPTS {
        match bed_conn::connection::BedConnection::connect(params.clone()).await {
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

/// Conecta el EDITOR (perfil `local`) como `LiveServerApi`.
async fn connect_admin() -> LiveServerApi {
    tokio::time::sleep(CONNECT_SETTLE).await;
    let params = ConnectParams::new(ADDRESS, editor_nickname(), load_local_identity())
        .command_timeout(COMMAND_TIMEOUT);
    LiveServerApi::new(Arc::new(connect_with_retries(params).await))
}

/// cldbid del editor: Book propio primero, base de clientes como respaldo.
async fn editor_cldbid(api: &LiveServerApi) -> u32 {
    if let Some(cldbid) = api.connection().book_snapshot().own_cldbid {
        return cldbid;
    }
    api.client_db_find(&editor_nickname(), false)
        .await
        .expect("clientdbfind del editor")
        .first()
        .map(|c| c.cldbid)
        .expect("el editor está en la base de clientes")
}

/// Archivo de estado único por test (fuera de `.data`).
fn temp_state_path(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("reloj del sistema")
        .as_nanos();
    std::env::temp_dir().join(format!("bed-core-probe-actions-live-{tag}-{nanos}.json"))
}

/// GuardedApi del arnés (G5 test mode, protegido [9], cldbid real).
async fn guarded_admin(api: &LiveServerApi) -> Arc<GuardedApi<LiveServerApi>> {
    let cldbid = editor_cldbid(api).await;
    Arc::new(GuardedApi::new(
        api.clone(),
        GuardConfig {
            protected_server_groups: vec![PROTECTED_SGID],
            editor_cldbid: cldbid,
            test_mode: true,
            ..GuardConfig::default()
        },
    ))
}

/// Gestor de probes del arnés con archivo de estado desechable.
fn manager_for(
    admin: Arc<GuardedApi<LiveServerApi>>,
    tag: &str,
) -> (ProbeManager<LiveServerApi>, PathBuf) {
    let mut params = ProbeParams::new(ADDRESS, PROBE_PREFIX);
    params.state_path = temp_state_path(tag);
    params.command_timeout = COMMAND_TIMEOUT;
    let state_path = params.state_path.clone();
    (ProbeManager::new(admin, params), state_path)
}

/// Preparación del FIXTURE (infraestructura del arnés, API cruda antes de
/// envolver en guards): sube `i_client_max_clones_ip` del Guest. Idempotente
/// (4.1 ya lo subió; el valor QUEDA persistido en el fixture).
async fn preparar_limite_clones_guest(api: &LiveServerApi) {
    let result = api
        .set_permissions(
            &PermTarget::ServerGroup { sgid: GUEST_SGID },
            &[PermEntry {
                name: "i_client_max_clones_ip".to_owned(),
                id: None,
                value: PermValue::Int(GUEST_CLONE_LIMIT),
                negated: false,
                skip: false,
            }],
        )
        .await;
    if let Err(e) = result {
        eprintln!(
            "[prep] WARN: no se pudo subir el límite de clones del Guest \
             (los probes serán rechazados como clones): {e}"
        );
    }
}

/// cid + nombre del canal por defecto del fixture (el que trae
/// `flag_default`): ahí entra cualquier probe al conectar.
async fn canal_por_defecto(api: &LiveServerApi) -> (String, u32) {
    let channels = api.channels().await.expect("channels del fixture");
    let default = channels
        .iter()
        .find(|c| c.props.flag_default == Some(true))
        .expect("el fixture trae canal por defecto");
    (default.name.clone(), default.cid)
}

/// `ActionCtx` del arnés: perm_names desde `permission_list()`, rutas
/// resueltas vía `channels()` y valores del probe vacíos (los llena
/// `fill_probe_values` si el test los necesita).
async fn build_ctx(api: &LiveServerApi, paths: &[String], own_channel: Option<u32>) -> ActionCtx {
    let mut perm_names = HashMap::new();
    for p in api.permission_list().await.expect("permissionlist") {
        perm_names.insert(p.id, p.name);
    }
    let mut channel_ids = HashMap::new();
    for path in paths {
        let cid = resolve_channel(api, &ChannelRef::Path(path.clone()))
            .await
            .unwrap_or_else(|e| panic!("ruta '{path}' no resuelve: {e}"));
        channel_ids.insert(path.clone(), cid);
    }
    ActionCtx {
        perm_names,
        channel_ids,
        own_channel,
        own_clid: None,
        probe_perm_values: HashMap::new(),
        // Campos de la Fase 2 (target/grupos de server/canal/scratch):
        // default (None/vacíos) — este arnés no los usa.
        ..ActionCtx::default()
    }
}

/// clid propio de la probe desde el registro vivo del gestor (el Book de su
/// conexión; [`Probe`] no expone la conexión). `clientmove` sin `clid`
/// desconecta al probe (ver doc de `actions::ActionCtx`).
fn own_clid_of(manager: &ProbeManager<LiveServerApi>, probe: &Probe) -> Option<u32> {
    manager
        .live_probes()
        .into_iter()
        .find(|info| info.uid == probe.uid)
        .and_then(|info| info.clid)
}

/// Llena `probe_perm_values` con los valores efectivos de la probe (máximo
/// entre SUS grupos, vía admin) — el mismo camino que usará 4.3.
async fn fill_probe_values(api: &LiveServerApi, probe: &Probe, ctx: &mut ActionCtx) {
    let groups = api
        .clients()
        .await
        .expect("clients del fixture")
        .into_iter()
        .find(|c| c.uid.as_deref() == Some(probe.uid.as_str()))
        .map(|c| c.server_groups)
        .unwrap_or_default();
    for name in ["i_client_talk_power", "b_client_request_talk_power"] {
        let value = max_group_perm(api, &groups, name).await.unwrap_or(0);
        ctx.probe_perm_values.insert(name.to_owned(), value);
    }
}

/// Limpieza best-effort de un grupo de prueba.
async fn cleanup_group(api: &LiveServerApi, id: u32) {
    let _ = api.delete_group(GroupKind::Server, id, true).await;
}

/// Cuántas entidades `[mcp-test]` quedan vivas (canales + grupos de server).
async fn scan_mcp_test(api: &LiveServerApi) -> (Vec<String>, Vec<String>) {
    let channels = api
        .channels()
        .await
        .expect("escaneo de canales")
        .into_iter()
        .filter(|c| c.name.contains("[mcp-test]"))
        .map(|c| c.name)
        .collect::<Vec<_>>();
    let groups = api
        .server_groups()
        .await
        .expect("escaneo de grupos")
        .into_iter()
        .filter(|g| g.name.contains("[mcp-test]"))
        .map(|g| g.name)
        .collect::<Vec<_>>();
    (channels, groups)
}

/// Barrido PREVIO de sobrantes de ESTE arnés (prefix `{TEST}`, p. ej. de un
/// run anterior que paniqueó a mitad): canales `force=true` y grupos
/// `force=true`. Idempotente; alcance limitado al prefijo del arnés (G5 pasa
/// por el prefijo).
async fn sweep_test_leftovers(api: &LiveServerApi) {
    let channels = api.channels().await.expect("channels previos");
    for c in channels.iter().filter(|c| c.name.starts_with(TEST)) {
        if let Err(e) = api.delete_channel(c.cid, true).await {
            eprintln!("[prep] WARN: no se pudo barrir el canal {}: {e}", c.name);
        }
    }
    let groups = api.server_groups().await.expect("grupos previos");
    for g in groups.iter().filter(|g| g.name.starts_with(TEST)) {
        if let Err(e) = api.delete_group(GroupKind::Server, g.id, true).await {
            eprintln!("[prep] WARN: no se pudo barrir el grupo {}: {e}", g.name);
        }
    }
}

// ---------------------------------------------------------------------------
// t01 — Probe INVITADA (solo Guest): crear → DENIED con nombre de permiso
// resuelto; join / mensaje / talk power según veredicto (se citan); hablar
// SE CALCULA.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn probe_actions_live_t01_invitada_crear_denied_y_calculos() {
    if requisitos().is_none() {
        return;
    }
    // 1) Admin primero + límite de clones del Guest + guards (G5).
    let api = connect_admin().await;
    preparar_limite_clones_guest(&api).await;
    let admin = guarded_admin(&api).await;
    let (manager, state_path) = manager_for(admin.clone(), "t01");
    sweep_test_leftovers(&api).await;

    // 2) Canal [mcp-test] del admin para el join de la probe y ctx con las
    //    rutas resueltas (patrón 4.3: el caller resuelve con la admin).
    let join_path = format!("{TEST} act-join");
    let join_cid = api
        .create_channel(
            &join_path,
            None,
            &ChannelProps {
                flag_permanent: Some(true),
                ..ChannelProps::default()
            },
        )
        .await
        .expect("canal de join");
    let (default_path, default_cid) = canal_por_defecto(&api).await;
    let mut ctx = build_ctx(&api, std::slice::from_ref(&join_path), Some(default_cid)).await;
    ctx.channel_ids.insert(default_path.clone(), default_cid);

    // 3) Probe invitada: grupos = Guest [11]. El clid propio viene del
    //    registro vivo del gestor (requerido para clientmove).
    let probe = manager.spawn("act1").await.expect("spawn act1");
    fill_probe_values(&api, &probe, &mut ctx).await;
    ctx.own_clid = own_clid_of(&manager, &probe);

    // 4) Acciones (los veredictos son el experimento; se citan como
    //    evidencia). El mensaje va ANTES del join: targetmode=1 apunta al
    //    canal donde la probe está (el default al conectar).
    let create = ProbeAction::CreateChannel {
        name: format!("{TEST} act-ch"),
        parent: None,
        permanent: false,
    };
    let create_out = actions::run_action(&probe, &create, &ctx).await;
    let send_out = actions::run_action(
        &probe,
        &ProbeAction::SendChannelMessage {
            text: format!("{TEST} ping desde la probe"),
        },
        &ctx,
    )
    .await;
    let talk_out = actions::run_action(&probe, &ProbeAction::RequestTalkPower, &ctx).await;
    let join_out = actions::run_action(
        &probe,
        &ProbeAction::JoinChannel {
            path: join_path.clone(),
            password: None,
        },
        &ctx,
    )
    .await;
    let speak_out = actions::compute_speak(&api, &probe, &join_path).await;

    // 5) Limpieza ANTES de los asserts (conexiones cerradas, fixture intacto).
    let cleanup = probe.cleanup().await;
    let del_join = api.delete_channel(join_cid, true).await;
    let (mcp_channels, mcp_groups) = scan_mcp_test(&api).await;
    api.connection()
        .disconnect()
        .await
        .expect("cierre del admin");
    let _ = std::fs::remove_file(&state_path);

    // ---- asserts ----
    cleanup.as_ref().expect("cleanup de act1");
    del_join.as_ref().expect("borrado del canal de join");

    // LA denegación esperada del invitado: 2568 con el nombre del permiso
    // resuelto vía perm_names (caps I: failed_permid=83 → i_channel_max_depth).
    let denied_perm = match &create_out {
        ProbeOutcome::Denied { perm, id, msg } => {
            assert_eq!(*id, 2568, "id de permisos: {create_out}");
            assert!(!msg.is_empty(), "msg del server presente");
            perm.clone()
        }
        other => panic!("crear como invitado DEBE ser Denied, llegó: {other:?}"),
    };
    let denied_perm = denied_perm.expect("el failed_permid se resolvió a nombre");
    eprintln!("[t01] EVIDENCIA Denied (invitada): {create_out} — perm resuelto: '{denied_perm}'");
    assert_eq!(
        denied_perm, "i_channel_max_depth",
        "caps I: la cadena del server falla en la profundidad"
    );

    // Join de un canal sin contraseña → permitido.
    assert!(
        matches!(&join_out, ProbeOutcome::Allowed { .. }),
        "join del invitado a canal abierto: {join_out:?}"
    );
    eprintln!("[t01] EVIDENCIA join: {join_out}");

    // Mensaje de canal: el veredicto del fixture se CITA. Observado (live):
    // Error 512 "invalid clientID" — TeaSpeak NO acepta targetmode=1 con
    // target=cid desde una conexión de cliente (la semántica del target de
    // canal difiere del SQ clásico); el mapeo lo entrega como Error y 4.3
    // lo muestra tal cual.
    assert!(
        !matches!(&send_out, ProbeOutcome::Computed { .. }),
        "el mensaje se INTENTA, no se calcula: {send_out:?}"
    );
    eprintln!("[t01] EVIDENCIA sendtextmessage: {send_out}");

    // Talk power pedido → SE CALCULA (invitada sin el permiso → denied).
    assert!(
        matches!(&talk_out, ProbeOutcome::Computed { allowed: false, .. }),
        "invitada sin b_client_request_talk_power → computed denied: {talk_out:?}"
    );
    eprintln!("[t01] EVIDENCIA request talk power (computed): {talk_out}");

    // "Hablar" SE CALCULA contra el canal de join (sin needed → permitido).
    let speak = speak_out.expect("compute_speak");
    assert!(
        matches!(&speak, ProbeOutcome::Computed { allowed: true, detail }
            if detail.contains(&format!("cid {join_cid}"))),
        "hablar en canal sin needed_talk_power → computed allowed: {speak:?}"
    );
    eprintln!("[t01] EVIDENCIA speak (computed): {speak}");

    // Limpieza total: cero entidades [mcp-test] en el escaneo fresco.
    assert!(
        mcp_channels.is_empty() && mcp_groups.is_empty(),
        "cero [mcp-test] tras la limpieza: canales {mcp_channels:?} grupos {mcp_groups:?}"
    );
}

// ---------------------------------------------------------------------------
// t02 — EL VALOR CENTRAL: la MISMA acción Denied → Allowed al asignar el
// grupo [mcp-test] con los permisos; luego edit + delete por la probe
// (tracking del canal creado y limpieza garantizada).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn probe_actions_live_t02_denied_luego_allowed_con_grupo() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;
    preparar_limite_clones_guest(&api).await;
    let admin = guarded_admin(&api).await;
    let (manager, state_path) = manager_for(admin.clone(), "t02");
    sweep_test_leftovers(&api).await;

    // Grupo de prueba del admin, con los permisos del experimento.
    let sgid = api
        .create_group(GroupKind::Server, &format!("{TEST} act-grp"), Some(1))
        .await
        .expect("grupo de prueba");
    api.set_permissions(
        &PermTarget::ServerGroup { sgid },
        &GRP_PERMS
            .iter()
            .map(|(name, value)| PermEntry {
                name: (*name).to_owned(),
                id: None,
                value: PermValue::Int(*value),
                negated: false,
                skip: false,
            })
            .collect::<Vec<_>>(),
    )
    .await
    .expect("permisos del grupo de prueba");

    let (default_path, default_cid) = canal_por_defecto(&api).await;
    let mut ctx = build_ctx(&api, std::slice::from_ref(&default_path), Some(default_cid)).await;

    let probe = manager.spawn("act2").await.expect("spawn act2");
    fill_probe_values(&api, &probe, &mut ctx).await;

    let ch2_path = format!("{TEST} act-ch2");
    let create = ProbeAction::CreateChannel {
        name: ch2_path.clone(),
        parent: None,
        permanent: false,
    };

    // ANTES: invitada → DENIED (se cita).
    let before = actions::run_action(&probe, &create, &ctx).await;

    // Se asigna el grupo [mcp-test] (G4: no protegido) y se REPITE la acción.
    probe.assign_groups(&[sgid]).await.expect("assign_groups");

    // DESPUÉS: ALLOWED con cid nuevo (se cita). El caller DEBE seguirlo para
    // el cleanup (no hay auto-tracking).
    let after = actions::run_action(&probe, &create, &ctx).await;
    let created_cid = match &after {
        ProbeOutcome::Allowed { detail } => detail
            .rsplit("cid=")
            .next()
            .and_then(|v| v.parse::<u32>().ok()),
        other => panic!("crear con el grupo DEBE ser Allowed, llegó: {other:?}"),
    };
    let created_cid = created_cid.expect("detail con cid");
    manager
        .track_channel(&probe.uid, created_cid)
        .await
        .expect("track_channel del canal creado por la probe");

    // El canal EXISTE en el árbol (visto por la admin) y resuelve por ruta.
    let channels = api.channels().await.expect("channels");
    assert!(
        channels
            .iter()
            .any(|c| c.cid == created_cid && c.name == ch2_path),
        "el canal creado por la probe está en el árbol: cid {created_cid}"
    );
    ctx.channel_ids.insert(ch2_path.clone(), created_cid);

    // Preparación del FIXTURE (nivel arnés): el canal nace con
    // i_channel_needed_delete_power = poder del creador (75) — TeaSpeak los
    // estampa en channelpermlist al crear (ver DIAG abajo) y su comparación
    // de delete es estricta (75 vs 75 → 2568, evidencia del run anterior).
    // El admin BAJA el needed a 0 para que la probe pruebe el poder de SU
    // grupo (75) — la preparación no usa poderes que la probe no tenga.
    api.set_permissions(
        &PermTarget::Channel { cid: created_cid },
        &[PermEntry {
            name: "i_channel_needed_delete_power".to_owned(),
            id: None,
            value: PermValue::Int(0),
            negated: false,
            skip: false,
        }],
    )
    .await
    .expect("bajar needed_delete del canal creado");

    // Diagnóstico (se cita como evidencia): permisos REALES del grupo y del
    // canal, leídos por la admin mientras el canal sigue vivo.
    let group_perms = api
        .permissions(&PermTarget::ServerGroup { sgid })
        .await
        .expect("permlist del grupo");
    let channel_perms = api
        .permissions(&PermTarget::Channel { cid: created_cid })
        .await
        .expect("channelpermlist del canal creado");

    // Con el canal propio: editar y borrar por la probe.
    let edit_out = actions::run_action(
        &probe,
        &ProbeAction::EditChannel {
            path: ch2_path.clone(),
            topic: Some(format!("{TEST} tema")),
        },
        &ctx,
    )
    .await;
    let topic_visible = api
        .channels()
        .await
        .expect("channels tras edit")
        .into_iter()
        .find(|c| c.cid == created_cid)
        .and_then(|c| c.props.topic.clone());
    let delete_out = actions::run_action(
        &probe,
        &ProbeAction::DeleteChannel {
            path: ch2_path.clone(),
        },
        &ctx,
    )
    .await;

    // Limpieza ANTES de los asserts.
    let cleanup = probe.cleanup().await;
    let channels_after = api.channels().await;
    let sgid_borrado = {
        cleanup_group(&api, sgid).await;
        api.server_groups().await
    };
    let (mcp_channels, mcp_groups) = scan_mcp_test(&api).await;
    api.connection()
        .disconnect()
        .await
        .expect("cierre del admin");
    let _ = std::fs::remove_file(&state_path);

    // ---- asserts ----
    cleanup.as_ref().expect("cleanup de act2");

    match &before {
        ProbeOutcome::Denied { perm, id, .. } => {
            assert_eq!(*id, 2568);
            let name = perm.clone().unwrap_or_default();
            eprintln!("[t02] EVIDENCIA DENIED (antes del grupo): {before} — perm: '{name}'");
        }
        other => panic!("ANTES del grupo DEBE ser Denied, llegó: {other:?}"),
    }
    eprintln!("[t02] EVIDENCIA ALLOWED (después del grupo): {after}");
    assert!(
        matches!(&after, ProbeOutcome::Allowed { .. }),
        "la misma acción pasa con el permiso: {after:?}"
    );
    eprintln!(
        "[t02] PAR Denied→Allowed de LA MISMA acción: \
         '{}' → '{}'",
        before, after
    );

    assert!(
        matches!(&edit_out, ProbeOutcome::Allowed { .. }),
        "editar su propio canal: {edit_out:?}"
    );
    eprintln!("[t02] EVIDENCIA edit: {edit_out}");
    assert_eq!(
        topic_visible.as_deref(),
        Some(format!("{TEST} tema").as_str()),
        "el topic quedó aplicado (visto por la admin)"
    );

    eprintln!(
        "[t02] DIAG grupo {sgid}: {:?}",
        group_perms
            .iter()
            .map(|e| format!("{}={}", e.name, e.value.raw()))
            .collect::<Vec<_>>()
    );
    eprintln!(
        "[t02] DIAG canal {created_cid}: {:?}",
        channel_perms
            .iter()
            .map(|e| format!("{}={}", e.name, e.value.raw()))
            .collect::<Vec<_>>()
    );

    assert!(
        matches!(&delete_out, ProbeOutcome::Allowed { .. }),
        "borrar su propio canal: {delete_out:?}"
    );
    eprintln!("[t02] EVIDENCIA delete: {delete_out}");
    let channels_after = channels_after.expect("channels tras cleanup");
    assert!(
        channels_after.iter().all(|c| c.cid != created_cid),
        "el canal creado por la probe fue borrado (cleanup la sigue)"
    );
    let sgid_borrado = sgid_borrado.expect("servergroups tras cleanup");
    assert!(
        sgid_borrado.iter().all(|g| g.id != sgid),
        "el grupo de prueba fue borrado"
    );

    // Escaneo fresco: cero [mcp-test].
    assert!(
        mcp_channels.is_empty() && mcp_groups.is_empty(),
        "cero [mcp-test] tras la limpieza: canales {mcp_channels:?} grupos {mcp_groups:?}"
    );
}

// ---------------------------------------------------------------------------
// t03 — Veredictos misceláneos: listar archivos y moverse a un canal
// [mcp-test] (se CITAN tal cual llegó el fixture) + escaneo final.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn probe_actions_live_t03_listfiles_move_y_escaneo_final() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;
    preparar_limite_clones_guest(&api).await;
    let admin = guarded_admin(&api).await;
    let (manager, state_path) = manager_for(admin.clone(), "t03");
    sweep_test_leftovers(&api).await;

    let move_path = format!("{TEST} act-move");
    let move_cid = api
        .create_channel(
            &move_path,
            None,
            &ChannelProps {
                flag_permanent: Some(true),
                ..ChannelProps::default()
            },
        )
        .await
        .expect("canal de move");
    let (default_path, default_cid) = canal_por_defecto(&api).await;
    let ctx = build_ctx(
        &api,
        &[move_path.clone(), default_path.clone()],
        Some(default_cid),
    )
    .await;

    let probe = manager.spawn("act3").await.expect("spawn act3");
    // clid propio (requerido por clientmove — ver doc de ActionCtx).
    let mut ctx = ctx;
    ctx.own_clid = own_clid_of(&manager, &probe);

    let list_out = actions::run_action(
        &probe,
        &ProbeAction::ListFiles {
            path: default_path.clone(),
        },
        &ctx,
    )
    .await;
    let move_out = actions::run_action(
        &probe,
        &ProbeAction::MoveTo {
            path: move_path.clone(),
        },
        &ctx,
    )
    .await;

    // Limpieza ANTES de los asserts.
    let cleanup = probe.cleanup().await;
    let del_move = api.delete_channel(move_cid, true).await;
    let (mcp_channels, mcp_groups) = scan_mcp_test(&api).await;
    api.connection()
        .disconnect()
        .await
        .expect("cierre del admin");
    let _ = std::fs::remove_file(&state_path);

    // ---- asserts ----
    cleanup.as_ref().expect("cleanup de act3");
    del_move.as_ref().expect("borrado del canal de move");

    // ListFiles: observado (live) → Error 256 "command not found":
    // `channelfilelist` NO existe en el protocolo de CLIENTE de TeaSpeak
    // 1.5.x (caps no lo ejercitó). El veredicto es honesto y 4.3 lo muestra
    // tal cual (la herramienta de archivos quedará oculta/Unsupported en la
    // Fase 5 si el server no la ofrece).
    assert!(
        !matches!(&list_out, ProbeOutcome::Computed { .. }),
        "listar archivos se INTENTA: {list_out:?}"
    );
    eprintln!("[t03] EVIDENCIA channelfilelist: {list_out}");

    // MoveTo a canal abierto del grupo Guest → esperado Allowed (se cita).
    assert!(
        matches!(&move_out, ProbeOutcome::Allowed { .. }),
        "moverse a canal abierto: {move_out:?}"
    );
    eprintln!("[t03] EVIDENCIA clientmove: {move_out}");

    // ESCANEO FINAL del arnés (último test del binario): cero [mcp-test].
    eprintln!("[t03] EVIDENCIA escaneo final: canales {mcp_channels:?} · grupos {mcp_groups:?}");
    assert!(
        mcp_channels.is_empty() && mcp_groups.is_empty(),
        "cero [mcp-test] tras TODO el arnés: canales {mcp_channels:?} grupos {mcp_groups:?}"
    );
}
