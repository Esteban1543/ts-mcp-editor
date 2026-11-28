//! Tests EN VIVO del gestor de probes (tarea 4.1) contra el fixture local
//! (servicio `teaspeak` de compose.dev.yaml, TeaSpeak 1.5.6 en
//! `teaspeak:9987`), con el perfil `local` ENROLADO como admin en
//! `./.data/bot-edicion/` (identidad cifrada con age; la passphrase llega en
//! `BOT_EDICION_MASTER_KEY` vía env_file del compose).
//!
//! Ejecutar DENTRO del contenedor dev, desde la raíz del proyecto:
//!
//! ```text
//! docker compose -f compose.dev.yaml run --rm dev \
//!   cargo test -p bed-core --features live -- --test-threads=1 probe_live
//! ```
//!
//! Disciplina del arnés (plan §6):
//! * `--test-threads=1`: todos los tests comparten el fixture y la identidad
//!   admin; el admin conecta PRIMERO (los probes son invitados que entran
//!   después).
//! * Sin `BOT_EDICION_MASTER_KEY` los tests se SALTAN con motivo (patrón de
//!   2.2 `live_api.rs`).
//! * Toda entidad lleva el prefijo `[mcp-test]`: el admin opera con
//!   `GuardedApi` en `test_mode` (G5) y los probes llevan nickname
//!   `[mcp-test] (TESTER-…)` — `clientdbdelete`/`set_server_group_member`
//!   del cleanup pasan los chequeos de prefijo de los guards.
//! * La identidad admin es PRECIOSA: jamás se imprime; los probes usan
//!   identidades desechables creadas por el gestor (`identity::create`).
//! * Los probes se borran POR CLDBID/UID (G4: nunca por nickname); el test
//!   verifica con `client_db_info` que la fila desapareció.
//! * Recuperación si un run rompe el fixture: host → `scripts/ts-reset.sh`,
//!   re-enrolar `cargo run -p bot-edicion -- enroll --profile local
//!   --host teaspeak --port 9987` con `BOT_EDICION_PRIVILEGE_KEY` de
//!   `./.data/teaspeak/admin_token.txt`.
//!
//! # Hallazgos live que condicionan el orden
//!
//! * El fixture rechaza conexiones seguidas con `error id=530` (join rate
//!   limit) y clona co-IP con `error id=521`: el admin conecta con pausa y
//!   reintentos (patrón 1.3/2.2) y la fábrica real de probes reintenta
//!   internamente (8 intentos × 5 s — la ventana de clones co-IP llega a
//!   ~31 s, caps K2).
//! * Los probes son INVITADOS y el grupo Guest del fixture NO trae
//!   `i_client_max_clones_ip` (default del server: 1 clon por IP, caps K):
//!   con el admin conectado, todo probe era rechazado con
//!   `ClientTooManyClonesConnected`. Los tests PREPARAN el fixture al
//!   arrancar (`preparar_limite_clones_guest`: sgid 11 → v=10, el valor del
//!   admin; intención declarada 0.0b "límite IP alto"). Preparación
//!   idempotente por la API cruda, nivel arnés 2.2, NO es una operación de
//!   la prueba.
//! * Un invitado NO puede `servergrouplist` (2568, `failed_permid=167` —
//!   evidencia 1.3 `connection_live.rs`): la sonda de conexión propia de un
//!   probe espera ESE error exacto.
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
use bed_core::guards::{GuardConfig, GuardedApi};
use bed_core::live::LiveServerApi;
use bed_core::model::{ChannelProps, GroupKind, PermEntry, PermTarget, PermValue};
use bed_core::probe::{Probe, ProbeError, ProbeManager, ProbeParams};

/// Dirección del fixture (servicio `teaspeak` de compose.dev.yaml).
const ADDRESS: &str = "teaspeak:9987";
/// Env con la passphrase age (env_file del compose).
const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
/// Env opcional que reubica el directorio de datos (igual que la CLI 1.6).
const DATA_DIR_ENV: &str = "BOT_EDICION_DATA_DIR";
/// Perfil enrolado como admin en el fixture local.
const PROFILE: &str = "local";
/// Prefijo de TODA entidad que crean estos tests (G5) — distinto del de 2.2.
const TEST: &str = "[mcp-test] 41";
/// Prefijo del nickname de los probes de este arnés.
const PROBE_PREFIX: &str = "[mcp-test]";
/// Apodo del EDITOR (D9; prefijo real leído del profiles.toml).
const DEFAULT_NICKNAME_PREFIX: &str = "Bot Edicion";
/// Grupo protegido real del fixture (Server Admin, sgid 9) para el G4.
const PROTECTED_SGID: u32 = 9;

/// Plazo de comando (igual que 1.3).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
/// Grupo Guest NORMAL del fixture (sgid 11): sin `i_client_max_clones_ip`
/// el default del server es 1 clon por IP (caps K: sólo el sgid 9 trae
/// v=10) y un probe invitado NO puede entrar mientras el admin (u otro
/// probe) esté conectado desde la misma IP — con la ventana residual de
/// ~31 s de K2. La intención declarada del fixture (0.0b: "límite IP alto")
/// exige preparar el grupo Guest con el mismo valor que el admin.
const GUEST_SGID: u32 = 11;
const GUEST_CLONE_LIMIT: i64 = 10;
/// Pausa antes de conectar el admin (asentamiento de clones del server).
const CONNECT_SETTLE: Duration = Duration::from_secs(2);
/// Reintentos de conexión del admin ante 530/521 (patrón 1.3).
const RETRY_ATTEMPTS: usize = 8;
const RETRY_PAUSE: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Helpers de entorno, identidad y conexión (replicado inline de la CLI 1.6 /
// 2.2: bed-core no puede depender del crate bin).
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
            "SKIP: {MASTER_KEY_ENV} no está definida: los tests live del gestor de probes \
             necesitan descifrar la identidad del perfil local (env_file del compose)"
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
/// (escaneo mínimo de la línea `nickname_prefix = "…"`, patrón de 2.2).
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
/// NUNCA imprime el material: los errores de la capa 1.4 solo llevan ruta.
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

/// Conecta el EDITOR (perfil `local`) como `LiveServerApi`.
async fn connect_admin() -> LiveServerApi {
    tokio::time::sleep(CONNECT_SETTLE).await;
    let params = ConnectParams::new(ADDRESS, editor_nickname(), load_local_identity())
        .command_timeout(COMMAND_TIMEOUT);
    LiveServerApi::new(Arc::new(connect_with_retries(params).await))
}

/// cldbid del editor: Book propio primero, base de clientes por nickname
/// como respaldo.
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

/// Archivo de estado único por test (fuera de `.data`: los tests no dejan
/// rastro en el directorio de datos del perfil).
fn temp_state_path(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("reloj del sistema")
        .as_nanos();
    std::env::temp_dir().join(format!("bed-core-probe-live-{tag}-{nanos}.json"))
}

/// Preparación del FIXTURE (infraestructura del arnés, nivel 2.2: va por la
/// API cruda, antes de envolver en guards — no es una operación de la
/// prueba): sube `i_client_max_clones_ip` del grupo Guest al valor del
/// admin. Sin ella, el default del server (1 clon/IP para quien no trae el
/// permiso) rechaza cualquier probe con el admin conectado desde la misma
/// IP (`ClientTooManyClonesConnected`, evidencia caps K/K2) y la intención
/// del fixture (0.0b: "límite IP alto") queda incumplida. Idempotente.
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
    match result {
        Ok(()) => eprintln!(
            "[prep] i_client_max_clones_ip={GUEST_CLONE_LIMIT} en el Guest (sgid {GUEST_SGID})"
        ),
        Err(e) => eprintln!(
            "[prep] WARN: no se pudo subir el límite de clones del Guest \
             (los probes serán rechazados como clones): {e}"
        ),
    }
}

// ---------------------------------------------------------------------------
// Flujo principal: spawn ×3 → track → assign → G4 → exec propio → cleanup →
// verificación de borrado → barrido sin huérfanas → fixture intacto.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t01_spawn_assign_g4_exec_cleanup_sweep() {
    if requisitos().is_none() {
        return;
    }
    // 1) El admin entra PRIMERO; se prepara el límite de clones del Guest
    //    (infraestructura del fixture, ver el helper) y luego se envuelve
    //    en guards (G5 test mode, protegido [9], cldbid real del editor).
    let api = connect_admin().await;
    preparar_limite_clones_guest(&api).await;
    let cldbid = editor_cldbid(&api).await;
    let admin = Arc::new(GuardedApi::new(
        api.clone(),
        GuardConfig {
            protected_server_groups: vec![PROTECTED_SGID],
            editor_cldbid: cldbid,
            test_mode: true,
            ..GuardConfig::default()
        },
    ));

    // 2) Gestor con el prefijo [mcp-test] y archivo de estado desechable.
    let mut params = ProbeParams::new(ADDRESS, PROBE_PREFIX);
    params.state_path = temp_state_path("t01");
    params.command_timeout = COMMAND_TIMEOUT;
    let state_path = params.state_path.clone();
    let manager = ProbeManager::new(admin.clone(), params);

    // 3) Spawn ×3. Si uno falla, se limpian los ya nacidos antes de abortar
    //    (sin huérfanas por un fallo parcial).
    let mut probes: Vec<Probe> = Vec::new();
    for suffix in ["p1", "p2", "p3"] {
        match manager.spawn(suffix).await {
            Ok(probe) => probes.push(probe),
            Err(e) => {
                for p in &probes {
                    let _ = p.cleanup().await;
                }
                panic!("spawn de '{suffix}' falló: {e}");
            }
        }
    }
    let nicks: Vec<String> = probes.iter().map(|p| p.nickname.clone()).collect();
    let cldbids: Vec<u32> = probes.iter().map(|p| p.cldbid).collect();
    let live_after_spawn = manager.live_probes();
    eprintln!("[t01] probes {} (cldbids {cldbids:?})", nicks.join(" · "));

    // 4) Canal [mcp-test] del admin, seguido por p1 para que su cleanup lo
    //    borre; grupo [mcp-test] nuevo para la asignación.
    let cid = api
        .create_channel(
            &format!("{TEST} probe chan"),
            None,
            &ChannelProps {
                flag_permanent: Some(true),
                ..ChannelProps::default()
            },
        )
        .await
        .expect("canal de prueba");
    manager
        .track_channel(&probes[0].uid, cid)
        .await
        .expect("track_channel");
    let sgid = api
        .create_group(GroupKind::Server, &format!("{TEST} probe grp"), Some(1))
        .await
        .expect("grupo de prueba");

    // 5) assign_groups a un grupo NO protegido → Ok (vía la GuardedApi).
    //    La pertenencia se verifica con `servergroupsbyclientid` por la
    //    conexión del admin (caps 853): `client_db_info` NO trae membresías
    //    por diseño de la API (la base de clientes las consulta aparte).
    let assign_ok = probes[0].assign_groups(&[sgid]).await;
    let membership = api
        .connection()
        .exec(&CommandBuilder::new("servergroupsbyclientid").arg("cldbid", probes[0].cldbid))
        .await;

    // 6) assign_groups al grupo PROTEGIDO (Server Admin 9) → G4, ANTES de
    //    tocar la admin (se cita el error como evidencia).
    let g4 = probes[1].assign_groups(&[PROTECTED_SGID]).await;

    // 7) exec por la CONEXIÓN PROPIA de un probe: invitado → servergrouplist
    //    DEBE fallar con 2568 (failed_permid=167, evidencia 1.3): demuestra
    //    que la conexión del probe funciona y llega el veredicto crudo.
    let guest_read = probes[2]
        .exec(&CommandBuilder::new("servergrouplist"))
        .await;

    // 8) Limpieza de los tres (orden documentado: disconnect → canales →
    //    membresías de grupos asignados → clientdbdelete por cldbid).
    let mut cleanups = Vec::new();
    for probe in &probes {
        cleanups.push(probe.cleanup().await);
    }
    let live_after_cleanup = manager.live_probes();
    let channels_after_cleanup = api.channels().await;
    // La fila borrada se verifica POR UID (G4: la clave del probe es el uid,
    // jamás el nickname): `clientdbfind -uid` sobre una fila eliminada da
    // 1281 (1281 = "no existe" — el camino que usa `client_db_info`, que en
    // TeaSpeak responde `client_database_id` y no `cldbid`, ver hallazgo).
    let mut db_finds = Vec::new();
    for probe in &probes {
        db_finds.push(api.client_db_find(&probe.uid, true).await);
    }

    // 9) Barrido: tras el cleanup no queda NADA que barrer.
    let report = manager.sweep_orphans().await.expect("sweep_orphans");

    // 10) Limpieza del grupo de prueba CON REGRESIÓN (e2e Fase 7): el
    //     cleanup del probe quitó la membresía ANTES del `clientdbdelete`,
    //     así que el grupo está VACÍO de verdad y `servergroupdel force=0`
    //     DEBE bastar. Una membresía zombi (la que dejó el bug) responde
    //     "the target group isn't empty" (4867) SIN miembros visibles en
    //     servergroupclientlist. Cierre del admin; el fixture queda intacto
    //     (server_info responde como el `profile test` de la CLI).
    api.delete_group(GroupKind::Server, sgid, false)
        .await
        .expect("grupo VACÍO tras el cleanup del probe (sin membresías zombi)");
    let info = api.server_info().await;
    api.connection()
        .disconnect()
        .await
        .expect("cierre del admin");
    let _ = std::fs::remove_file(&state_path);

    // ---- asserts (conexiones ya cerradas) ----
    for (nick, probe) in nicks.iter().zip(&probes) {
        assert_eq!(nick, &probe.nickname);
        assert!(
            probe.uid.len() > 20,
            "uid base64 de la identidad: {}",
            probe.uid
        );
    }
    assert!(
        nicks.iter().all(|n| n.starts_with("[mcp-test] (TESTER-")),
        "D9+G5: {nicks:?}"
    );
    assert!(
        cldbids.iter().all(|c| *c > 0),
        "cldbid resuelto para cada probe: {cldbids:?}"
    );
    assert_eq!(live_after_spawn.len(), 3, "tres probes vivos");

    assign_ok.expect("assign_groups de grupo normal");
    let membership = membership.expect("servergroupsbyclientid del admin");
    let member_of: Vec<u32> = membership
        .iter()
        .filter_map(|part| part.get("sgid").and_then(|v| v.parse().ok()))
        .collect();
    assert!(
        member_of.contains(&sgid),
        "p1 quedó en el grupo de prueba: {member_of:?}"
    );

    let g4 = g4.expect_err("assign_groups([9]) DEBE ser rechazado por G4");
    assert!(
        matches!(
            g4,
            ProbeError::Guard4 {
                sgid: PROTECTED_SGID
            }
        ),
        "error G4 exacto: {g4:?}"
    );
    eprintln!("[t01] G4 bloqueó como debe: {g4}");

    let guest_read = guest_read.expect_err("un invitado no puede servergrouplist");
    assert!(
        matches!(
            guest_read,
            ProbeError::Api(ApiError::Server(TsError::InsufficientPermissions {
                failed_permid: Some(167),
                ..
            }))
        ),
        "2568 con failed_permid=167 (veredicto crudo), llegó {guest_read:?}"
    );
    eprintln!("[t01] probe exec servergrouplist → {guest_read}");

    for cleanup in &cleanups {
        cleanup.as_ref().expect("cleanup sin errores");
    }
    assert!(
        live_after_cleanup.is_empty(),
        "registro vivo vacío tras cleanup"
    );
    assert!(
        channels_after_cleanup
            .expect("channels")
            .iter()
            .all(|c| c.cid != cid),
        "el canal seguido fue borrado por el cleanup"
    );
    assert!(
        db_finds
            .iter()
            .all(|find| matches!(find, Err(ApiError::Server(TsError::Empty { .. })))),
        "1281 al buscar por uid: las tres filas de DB borradas POR CLDBID (G4): {db_finds:?}"
    );
    assert_eq!(
        report.swept, 0,
        "nada que barrer tras el cleanup: {report:?}"
    );
    assert!(report.errors.is_empty(), "{report:?}");
    assert!(
        info.expect("server_info").version.starts_with("1.5"),
        "el fixture sigue vivo tras el ciclo completo"
    );
    eprintln!(
        "[t01] ciclo completo de probes OK (sweep: {} barridas)",
        report.swept
    );
}

// ---------------------------------------------------------------------------
// Huérfanas: una entrada del archivo de estado que el registro vivo no
// conoce se limpia por barrido (simulación del recovery tras panic/crash).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t02_sweep_orphans_limpia_una_huerfana() {
    if requisitos().is_none() {
        return;
    }
    let api = connect_admin().await;
    preparar_limite_clones_guest(&api).await;
    let cldbid = editor_cldbid(&api).await;
    let admin = Arc::new(GuardedApi::new(
        api.clone(),
        GuardConfig {
            protected_server_groups: vec![PROTECTED_SGID],
            editor_cldbid: cldbid,
            test_mode: true,
            ..GuardConfig::default()
        },
    ));

    let mut params = ProbeParams::new(ADDRESS, PROBE_PREFIX);
    params.state_path = temp_state_path("t02");
    params.command_timeout = COMMAND_TIMEOUT;
    let state_path = params.state_path.clone();
    let manager = ProbeManager::new(admin, params);

    // El probe conecta y su fila queda en la DB del fixture…
    let probe = manager.spawn("crash").await.expect("spawn del probe");
    let victim_cldbid = probe.cldbid;
    assert!(victim_cldbid > 0);
    eprintln!(
        "[t02] probe '{}' con cldbid {victim_cldbid} se 'crashea' (handle soltado sin cleanup)",
        probe.nickname
    );

    let victim_uid = probe.uid.clone();
    // …y el proceso 'muere': soltamos el handle SIN cleanup. La entrada del
    // run real sigue en registro+archivo (la limpia un repaso posterior);
    // la HUÉRFANA simulada apunta a la MISMA fila con un uid que este run no
    // conoce, exactamente como la vería el proceso SIGUIENTE.
    drop(probe);
    let orphan = bed_core::probe::ProbeRecord {
        uid: format!("sim-orphan-{victim_cldbid}"),
        nickname: "[mcp-test] (TESTER-crash)".to_owned(),
        cldbid: victim_cldbid,
        created_channels: Vec::new(),
        assigned_groups: Vec::new(),
        spawned_at: 1,
    };
    bed_core::probe::state::save_state(&state_path, &[orphan]).expect("seed del archivo");

    let report = manager.sweep_orphans().await.expect("sweep_orphans");
    // La fila borrada se verifica POR UID (G4): `clientdbfind -uid` sobre la
    // fila eliminada responde 1281 (client_db_info no sirve para verificar
    // aquí: TeaSpeak responde client_database_id y 2.2 filtra por cldbid).
    let row_after = api.client_db_find(&victim_uid, true).await;
    api.connection()
        .disconnect()
        .await
        .expect("cierre del admin");
    let _ = std::fs::remove_file(&state_path);

    assert_eq!(report.swept, 1, "la huérfana se limpió: {report:?}");
    assert!(report.errors.is_empty(), "{report:?}");
    assert!(
        matches!(row_after, Err(ApiError::Server(TsError::Empty { .. }))),
        "1281 por uid: la fila del probe 'crasheado' fue borrada POR CLDBID: {row_after:?}"
    );
    eprintln!("[t02] barrido limpió la huérfana (swept={})", report.swept);
}
