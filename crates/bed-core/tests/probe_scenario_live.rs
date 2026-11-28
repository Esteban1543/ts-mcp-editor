//! Tests EN VIVO del runner de escenarios (tarea 4.3, cierra la FASE 4)
//! contra el fixture local (`teaspeak:9987`, perfil `local` enrolado),
//! siguiendo el arnés de `probe_actions_live.rs` (4.2): admin `GuardedApi`
//! en `test_mode` (G5), probes con identidad desechable y limpieza
//! garantizada, todo `[mcp-test]`.
//!
//! ```text
//! docker compose -f compose.dev.yaml run --rm dev \
//!   cargo test -p bed-core --features live -- --test-threads=1 probe_scenario_live
//! ```
//!
//! EL ESCENARIO DE ACEPTACIÓN DEL PLAN (4.3: "`[mcp-test] Guest` sin
//! `b_channel_create_temporary` → Denied; tras asignar → Allowed"):
//!
//! 1. el admin crea el grupo `[mcp-test] scn-guest` SIN
//!    `b_channel_create_temporary` (join power 5 < 25 del canal);
//! 2. el admin crea el canal `[mcp-test] scn-restricted` con
//!    `i_channel_needed_join_power=25` → join DENEGADO para invitados
//!    (determinista; 4.2 vio join por defecto permitido a power 0 vs 0);
//! 3. caso "guest" (invitada, sin grupos): join → Denied, create → Denied;
//! 4. caso "vip": grupo `[mcp-test] scn-vip` CON
//!    `b_channel_create_temporary=1` + `i_channel_join_power=30` +
//!    `i_channel_max_depth=2` + `b_channel_join_permanent=1` (hallazgo live:
//!    entrar en un canal PERMANENTE exige además ese bool) → join →
//!    Allowed, create → Allowed;
//! 5. caso "mixed" (con el grupo scn-guest): expectativas Per MEZCLADAS
//!    (Denied/Any/Denied) verificando `Expect::Per` en vivo;
//! 6. las tablas renderizadas EN (y una línea ES) se CITAN como evidencia;
//! 7. limpieza: probes (dentro de run_case), grupos y canal del admin, y
//!    escaneo fresco con CERO `[mcp-test]` (citado).
//!
//! Sin `BOT_EDICION_MASTER_KEY` los tests se SALTAN con motivo.
#![cfg(feature = "live")]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bed_conn::connection::ConnectParams;
use bed_conn::identity::{self, Identity};
use bed_conn::secrets::AgeFileStore;

use bed_core::api::ServerApi;
use bed_core::catalog::{Catalog, CatalogView};
use bed_core::guards::{GuardConfig, GuardedApi};
use bed_core::live::LiveServerApi;
use bed_core::model::{ChannelProps, GroupKind, PermEntry, PermTarget, PermValue};
use bed_core::probe::scenario::{
    Expect, ExpectedOutcome, ScenarioAction, ScenarioCase, run_scenario,
};
use bed_core::probe::{ProbeManager, ProbeParams};

/// Dirección del fixture (servicio `teaspeak` de compose.dev.yaml).
const ADDRESS: &str = "teaspeak:9987";
/// Env con la passphrase age (env_file del compose).
const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
/// Env opcional que reubica el directorio de datos (igual que la CLI 1.6).
const DATA_DIR_ENV: &str = "BOT_EDICION_DATA_DIR";
/// Perfil enrolado como admin en el fixture local.
const PROFILE: &str = "local";
/// Prefijo de TODA entidad que crea este arnés (G5) — distinto del de 4.1/4.2.
const TEST: &str = "[mcp-test] scn";
/// Prefijo del nickname de los probes de este arnés (D9/G5).
const PROBE_PREFIX: &str = "[mcp-test]";
/// Apodo del EDITOR (D9; prefijo real leído del profiles.toml).
const DEFAULT_NICKNAME_PREFIX: &str = "Bot Edicion";
/// Grupo protegido real del fixture (Server Admin, sgid 9) para el G4.
const PROTECTED_SGID: u32 = 9;

/// Plazo de comando (igual que 1.3).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
/// Grupo Guest NORMAL del fixture (sgid 11): la preparación de 4.1/4.2 subió
/// `i_client_max_clones_ip` a 10 y ESE valor QUEDA PERSISTIDO en el fixture
/// (ver `preparar_limite_clones_guest`, idempotente).
const GUEST_SGID: u32 = 11;
const GUEST_CLONE_LIMIT: i64 = 10;
/// Pausa antes de conectar el admin (asentamiento de clones del server).
const CONNECT_SETTLE: Duration = Duration::from_secs(2);
/// Reintentos de conexión del admin ante 530/521 (patrón 1.3).
const RETRY_ATTEMPTS: usize = 8;
const RETRY_PAUSE: Duration = Duration::from_secs(5);

/// Join power del grupo scn-guest: MENOR que el needed del canal restringido
/// (25) → join denegado de forma determinista.
const GUEST_JOIN_POWER: i64 = 5;
/// Join power del grupo scn-vip: MAYOR que el needed (25) → join permitido.
const VIP_JOIN_POWER: i64 = 30;
/// Needed join power del canal restringido.
const RESTRICTED_JOIN_POWER: i64 = 25;
// ---------------------------------------------------------------------------
// Helpers de entorno, identidad y conexión (replicado inline de la CLI 1.6 /
// probe_actions_live.rs: bed-core no puede depender del crate bin).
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
            "SKIP: {MASTER_KEY_ENV} no está definida: los tests live de escenarios \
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
    std::env::temp_dir().join(format!("bed-core-probe-scenario-live-{tag}-{nanos}.json"))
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

/// Entrada de permiso rápida (D6: por nombre).
fn entry(name: &str, value: i64) -> PermEntry {
    PermEntry {
        name: name.to_owned(),
        id: None,
        value: PermValue::Int(value),
        negated: false,
        skip: false,
    }
}

/// Preparación del FIXTURE (infraestructura del arnés, API cruda antes de
/// envolver en guards): sube `i_client_max_clones_ip` del Guest. Idempotente
/// (4.1 ya lo subió; el valor QUEDA persistido en el fixture).
async fn preparar_limite_clones_guest(api: &LiveServerApi) {
    let result = api
        .set_permissions(
            &PermTarget::ServerGroup { sgid: GUEST_SGID },
            &[entry("i_client_max_clones_ip", GUEST_CLONE_LIMIT)],
        )
        .await;
    if let Err(e) = result {
        eprintln!(
            "[prep] WARN: no se pudo subir el límite de clones del Guest \
             (los probes serán rechazados como clones): {e}"
        );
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

/// Barrido PREVIO de sobrantes de ESTE arnés (prefijo `{TEST}`, p. ej. de un
/// run anterior que paniqueó a mitad). Idempotente; alcance limitado al
/// prefijo del arnés (G5 pasa por el prefijo).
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
// EL test: escenario de aceptación del plan + expectativas Per mezcladas.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn probe_scenario_live_aceptacion_del_plan_y_per_mixto() {
    if requisitos().is_none() {
        return;
    }
    // 1) Admin primero + límite de clones del Guest + guards (G5).
    let api = connect_admin().await;
    preparar_limite_clones_guest(&api).await;
    let admin = guarded_admin(&api).await;
    let (manager, state_path) = manager_for(admin.clone(), "aceptacion");
    sweep_test_leftovers(&api).await;

    // (1) Grupo [mcp-test] scn-guest SIN b_channel_create_temporary
    //     (plan 4.3: crear sigue DENIED con él asignado — lo usa el caso
    //     "mixed"), con join power bajo para el join denegado.
    let guest_sgid = api
        .create_group(GroupKind::Server, &format!("{TEST}-guest"), Some(1))
        .await
        .expect("grupo scn-guest");
    api.set_permissions(
        &PermTarget::ServerGroup { sgid: guest_sgid },
        &[entry("i_channel_join_power", GUEST_JOIN_POWER)],
    )
    .await
    .expect("join power del grupo guest");

    // (2) Grupo [mcp-test] scn-vip CON crear temporales + join 30 + depth 2.
    let vip_sgid = api
        .create_group(GroupKind::Server, &format!("{TEST}-vip"), Some(1))
        .await
        .expect("grupo scn-vip");
    api.set_permissions(
        &PermTarget::ServerGroup { sgid: vip_sgid },
        &[
            entry("b_channel_create_temporary", 1),
            entry("i_channel_join_power", VIP_JOIN_POWER),
            entry("i_channel_max_depth", 2),
            // Hallazgo live (run 1): el canal restringido nace PERMANENTE y
            // TeaSpeak exige ADEMÁS b_channel_join_permanent para entrar en
            // un canal permanente (30 > 25 no basta sin el bool).
            entry("b_channel_join_permanent", 1),
        ],
    )
    .await
    .expect("permisos del grupo vip");

    // (3) Canal restringido: needed_join_power=25 → invitados DENIED
    //     (5 < 25), vip ALLOWED (30 > 25). Permanente: sobrevive a las
    //     probes y lo borra ESTE arnés al final.
    let restricted_path = format!("{TEST}-restricted");
    let restricted_cid = api
        .create_channel(
            &restricted_path,
            None,
            &ChannelProps {
                flag_permanent: Some(true),
                ..ChannelProps::default()
            },
        )
        .await
        .expect("canal restringido");
    api.set_permissions(
        &PermTarget::Channel {
            cid: restricted_cid,
        },
        &[entry("i_channel_needed_join_power", RESTRICTED_JOIN_POWER)],
    )
    .await
    .expect("needed_join_power del canal restringido");

    // Vista del catálogo para la traducción de permisos (plan 4.3).
    let live_perms = api.permission_list().await.expect("permissionlist");
    let view = CatalogView::merge(Catalog::embedded(), &live_perms);

    let create_name = format!("{TEST}-vip-ch");
    let join_restricted = || ScenarioAction::JoinChannel {
        path: restricted_path.clone(),
        password: None,
    };
    let create_channel = || ScenarioAction::CreateChannel {
        name: create_name.clone(),
        parent: None,
        permanent: false,
    };

    // Los tres casos del escenario.
    let cases = vec![
        // (4) Invitada SIN grupos: join y create DENIED (plan 4.3).
        ScenarioCase {
            name: "guest".to_owned(),
            as_server_groups: vec![],
            as_channel_group: None,
            actions: vec![join_restricted(), create_channel()],
            expect: Expect::All(ExpectedOutcome::Denied),
        },
        // (5) Con el grupo vip: las MISMAS acciones → ALLOWED.
        ScenarioCase {
            name: "vip".to_owned(),
            as_server_groups: vec![vip_sgid],
            as_channel_group: None,
            actions: vec![join_restricted(), create_channel()],
            expect: Expect::All(ExpectedOutcome::Allowed),
        },
        // (6) Expectativas Per MEZCLADAS (Denied/Any/Denied) con el grupo
        //     scn-guest: join denegado, create lo que sea (Any), y el talk
        //     power pedido se CALCULA denegado (sin
        //     b_client_request_talk_power → Computed denied cumple Denied).
        ScenarioCase {
            name: "mixed".to_owned(),
            as_server_groups: vec![guest_sgid],
            as_channel_group: None,
            actions: vec![
                join_restricted(),
                create_channel(),
                ScenarioAction::RequestTalkPower,
            ],
            expect: Expect::Per(vec![
                ExpectedOutcome::Denied,
                ExpectedOutcome::Any,
                ExpectedOutcome::Denied,
            ]),
        },
    ];

    // (7) Corre el escenario: cada caso con una probe nueva y cleanup
    //     garantizado dentro de run_case (canales creados seguidos).
    let results = run_scenario(&manager, &admin, &cases, &view).await;

    // Limpieza del RESTO del arnés ANTES de los asserts (fixture intacto).
    cleanup_group(&api, guest_sgid).await;
    cleanup_group(&api, vip_sgid).await;
    let del_restricted = api.delete_channel(restricted_cid, true).await;
    let (mcp_channels, mcp_groups) = scan_mcp_test(&api).await;
    api.connection()
        .disconnect()
        .await
        .expect("cierre del admin");
    let _ = std::fs::remove_file(&state_path);

    // ---- asserts + evidencia ----
    assert_eq!(results.len(), 3, "una tabla por caso: {results:?}");
    for result in &results {
        // TABLA EN completa por caso (evidencia citada).
        eprintln!(
            "[scn] TABLA EN — caso '{}':\n{}",
            result.case,
            result.render_table()
        );
        assert!(
            result.pass,
            "el caso '{}' debe pasar ENTERO (expectativas = realidad): {}",
            result.case,
            result.render_table()
        );
        assert_eq!(
            result.case,
            cases
                .iter()
                .find(|c| c.name == result.case)
                .expect("caso")
                .name
        );
    }

    // Una línea ES del caso vip (superficie bilingüe, D10).
    let es_line = results[1]
        .render_table_es()
        .lines()
        .next()
        .expect("al menos una línea")
        .to_owned();
    eprintln!("[scn] LÍNEA ES: {es_line}");
    assert!(
        es_line.contains("caso 'vip'") && es_line.contains("esperado PERMITIDO"),
        "{es_line}"
    );

    // El permiso denegado quedó nombrado en las filas DENIED del invitado.
    for row in &results[0].rows {
        assert_eq!(row.expected, "DENIED");
        assert!(
            row.perm.is_some(),
            "el 2568 del invitado trae failed_permid resuelto: {}",
            row.actual
        );
        eprintln!(
            "[scn] guest DENIED perm: {}",
            row.perm.as_deref().unwrap_or("?")
        );
    }

    // Limpieza: probes fuera del registro vivo (run_case limpió cada una),
    // canal del admin borrado y escaneo fresco CERO [mcp-test] (citado).
    assert!(
        manager.live_probes().is_empty(),
        "las probes de los 3 casos quedaron limpias: {:?}",
        manager.live_probes()
    );
    del_restricted
        .as_ref()
        .expect("borrado del canal restringido");
    eprintln!("[scn] EVIDENCIA escaneo final: canales {mcp_channels:?} · grupos {mcp_groups:?}");
    assert!(
        mcp_channels.is_empty() && mcp_groups.is_empty(),
        "cero [mcp-test] tras la limpieza: canales {mcp_channels:?} grupos {mcp_groups:?}"
    );
}
