//! Tests EN VIVO del executor (tarea 3.4) contra el fixture local (servicio
//! `teaspeak` de compose.dev.yaml, TeaSpeak 1.5.6 en `teaspeak:9987`), con
//! el perfil `local` ENROLADO como admin en `./.data/bot-edicion/`
//! (identidad cifrada con age; la passphrase llega en
//! `BOT_EDICION_MASTER_KEY` vía env_file del compose).
//!
//! La ACEPTACIÓN del plan para 3.4: snapshot → cambios → restore → diff
//! vacío. El round-trip completo: (1) pre-snapshot S0 AUTOMÁTICO del apply
//! (escrito en disco y re-leído para el diff); (2) aplicar un plan que crea
//! un grupo con permisos (incl. exclusivos TeaSpeak) + canal raíz + hijo +
//! permiso de canal + membresía del admin; (3) capturar S1; (4) construir
//! el plan de RESTORE con `plan_from_diff(diff(S1, S0), S1, …)` y aplicarlo;
//! (5) capturar S2; (6) verificar `diff(S0, S2)` sin altas/bajas de canales
//! ni grupos y sin rastro del espacio de este arnés, más escaneos FRESCOS a
//! cero; (7) el perfil sigue sano (`profile test local` se ejecuta aparte
//! por la aceptación de la tarea).
//!
//! Ejecutar DENTRO del contenedor dev, desde la raíz del proyecto:
//!
//! ```text
//! docker compose -f compose.dev.yaml run --rm dev \
//!   cargo test -p bed-core --features live -- --test-threads=1 executor_live
//! ```
//!
//! Disciplina del arnés (plan §6, patrón de 2.2 `live_api.rs` y 3.1):
//! * Espacio de nombres propio `[mcp-test] 34` (tarea 3.4); al final cada
//!   test verifica con listados FRESCOS que quedan CERO.
//! * `--test-threads=1`: los dos tests comparten el fixture y la identidad.
//! * Sin `BOT_EDICION_MASTER_KEY` los tests se SALTAN con motivo.
//! * La identidad admin es PRECIOSA: jamás se imprime ni se reescribe.
//! * Recuperación si un run rompe el fixture: host → `scripts/ts-reset.sh`,
//!   re-enrolar con la key de `./.data/teaspeak/admin_token.txt`.
//!
//! # Desviaciones documentadas frente al brief de la tarea
//!
//! * Los planes se CONSTRUYEN con `GuardConfig::test_mode = false`. Con
//!   `test_mode = true` el chequeo estático G5 del planner rechazaría los
//!   pasos de membresía del admin: `member_steps` exige el prefijo también
//!   en el NICKNAME del cliente y el apodo del EDITOR («Bot Edicion
//!   (EDITOR)») no lleva `[mcp-test]`. La disciplina de prefijo se refuerza
//!   igualmente por otra vía: TODAS las entidades que crean los planes la
//!   llevan, y los escaneos frescos del final la verifican a cero.
//! * El planner planea TODOS los ajustes del servidor que difieran entre
//!   capturas, incluidos los CONTADORES de la vista
//!   (`virtualserver_clientsonline`/`virtualserver_channelsonline`, que
//!   cambian al crear/borrar canales). `serveredit` no puede fijar
//!   contadores, así que el test los EXCLUYE del diff antes de planificar
//!   el restore (limitación v1 del planner, reportada al orquestador).
//! * El `current` de `plan_from_diff` para el restore es S1 (el estado del
//!   que se parte): el planner lo necesita para calcular `force` de los
//!   borrados (el root TIENE hijo en S1 ⇒ force=1) — no S0.
//! * El diff del restore se RECORTA al espacio propio (`[mcp-test] 34`):
//!   el fixture lo comparten los arneses paralelos y su churn entre S0 y S1
//!   no es restaurable por este plan (detalles en `restore_plan`).
//!
//! # Hallazgos live que condicionan el orden
//!
//! * El fixture rechaza conexiones seguidas con `error id=530` (join rate
//!   limit) y clonas co-IP con `error id=521`: la conexión lleva PAUSA y
//!   reintentos (patrón 1.3/2.2) y los DOS tests comparten el espacio
//!   `[mcp-test] 34` con pre-sweep idempotente.
//! * TeaSpeak mueve al CREADOR dentro del canal que crea (quirk caps A/M):
//!   antes de capturar/restaurar se saca al admin con `clientmove`.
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
use bed_core::catalog::Lang;
use bed_core::diff::{self};
use bed_core::executor::Executor;
use bed_core::guards::{GuardConfig, GuardedApi};
use bed_core::live::LiveServerApi;
use bed_core::model::{ChannelProps, GroupKind, PermEntry, PermValue};
use bed_core::planner::{ChangePlan, PlanOp, PlanStep, plan_from_diff};
use bed_core::snapshot::{Snapshot, capture};

/// Dirección del fixture (servicio `teaspeak` de compose.dev.yaml).
const ADDRESS: &str = "teaspeak:9987";
/// Env con la passphrase age (env_file del compose).
const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
/// Env opcional que reubica el directorio de datos (igual que la CLI 1.6).
const DATA_DIR_ENV: &str = "BOT_EDICION_DATA_DIR";
/// Perfil enrolado como admin en el fixture local.
const PROFILE: &str = "local";
/// Prefijo de TODA entidad que crea este arnés (G5; espacio de la tarea 3.4).
const TEST: &str = "[mcp-test] 34";
/// Entidades del round-trip (nombres que van DENTRO de los planes).
const GRP: &str = "[mcp-test] 34 exec grp";
const ROOT: &str = "[mcp-test] 34 exec root";
const SUB: &str = "[mcp-test] 34 exec root/[mcp-test] 34 exec sub";
/// Apodo del EDITOR (D9; se lee el prefijo del profiles.toml real).
const DEFAULT_NICKNAME_PREFIX: &str = "Bot Edicion";

/// Plazo de comando (igual que 1.3).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
/// Pausa antes de conectar (asentamiento del conteo de clones por uid).
const CONNECT_SETTLE: Duration = Duration::from_secs(2);
/// Reintentos de conexión ante el 530/521 del fixture (patrón 1.3/2.2).
const RETRY_ATTEMPTS: usize = 8;
const RETRY_PAUSE: Duration = Duration::from_secs(5);

/// Contadores de la VISTA que `serveredit` no puede fijar y que el plan de
/// restore no debe intentar (ver desviación en la cabecera del módulo).
const VIEW_COUNTERS: [&str; 3] = [
    "virtualserver_clientsonline",
    "virtualserver_channelsonline",
    "virtualserver_created",
];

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
            "SKIP: {MASTER_KEY_ENV} no está definida: los tests live del executor necesitan \
             descifrar la identidad del perfil {PROFILE} (env_file del compose)"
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
/// (mismo escaneo mínimo que 2.2/3.1: bed-core no puede depender de toml).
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

/// Entrada de permiso rápida para los lotes de los planes.
fn pe(name: &str, value: PermValue) -> PermEntry {
    PermEntry {
        name: name.to_owned(),
        id: None,
        value,
        negated: false,
        skip: false,
    }
}

/// Paso hecho a mano para los planes del arnés (el executor no lee el flag
/// `destructive`: la enforcement son los guards).
fn stepf(id: usize, op: PlanOp, entity: &str) -> PlanStep {
    PlanStep {
        id,
        op,
        entity: entity.to_owned(),
        destructive: false,
    }
}

// ---------------------------------------------------------------------------
// Arnés: limpieza y escaneos del espacio propio
// ---------------------------------------------------------------------------

/// BARRE cualquier resto del espacio de ESTE arnés (`[mcp-test] 34`):
/// canales, grupos de server/canal, tokens y filas de la base de clientes.
/// La usan los tests AL EMPEZAR (idempotencia: un run previo fallido no
/// envenena este — nombres duplicados → 4865) y al final como red de
/// seguridad antes del escaneo fresco. Devuelve lo borrado (evidencia).
async fn sweep_mcp_test(api: &LiveServerApi) -> Vec<String> {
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
            Ok(()) => {
                swept.push(format!("channel group {} ({})", group.id, group.name));
            }
            Err(e) => eprintln!(
                "[sweep] WARN: no se pudo barrir el grupo de canal {}: {e:?}",
                group.id
            ),
        }
    }
    match api.tokens().await {
        Ok(tokens) => {
            for token in tokens.iter().filter(|t| t.description.contains(TEST)) {
                // El VALOR de la key jamás se imprime: solo el resultado.
                match api.token_delete(&token.token).await {
                    Ok(()) => swept.push(format!("token ({})", token.description)),
                    Err(e) => eprintln!("[sweep] WARN: no se pudo barrir un token: {e}"),
                }
            }
        }
        // Sin tokens: 1281 (observado).
        Err(ApiError::Server(TsError::Empty { .. })) => {}
        Err(e) => panic!("tokenlist: {e}"),
    }
    match api.client_db_find(TEST, false).await {
        Ok(rows) => {
            for client in rows {
                match api.client_db_delete(client.cldbid).await {
                    Ok(()) => {
                        swept.push(format!("db client {} ({})", client.cldbid, client.nickname));
                    }
                    Err(e) => eprintln!("[sweep] WARN: no se pudo barrir {}: {e}", client.cldbid),
                }
            }
        }
        // Sin filas: 1281 (observado).
        Err(ApiError::Server(TsError::Empty { .. })) => {}
        Err(e) => panic!("clientdbfind: {e}"),
    }
    swept
}

/// Escaneo FRESCO: entidades del espacio de ESTE arnés en canales, grupos,
/// tokens y base de clientes. Vacío = limpio (evidencia que se cita).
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
    match api.tokens().await {
        Ok(tokens) => {
            for token in tokens.iter().filter(|t| t.description.contains(TEST)) {
                dirty.push(format!("token ({})", token.description));
            }
        }
        Err(ApiError::Server(TsError::Empty { .. })) => {}
        Err(e) => panic!("tokenlist: {e}"),
    }
    match api.client_db_find(TEST, false).await {
        Ok(rows) => {
            for client in rows {
                dirty.push(format!("db client {} ({})", client.cldbid, client.nickname));
            }
        }
        Err(ApiError::Server(TsError::Empty { .. })) => {}
        Err(e) => panic!("clientdbfind: {e}"),
    }
    dirty
}

// ---------------------------------------------------------------------------
// Executor y planes del arnés
// ---------------------------------------------------------------------------

/// Config de guards del executor live: protegido [9] (el Server Admin normal
/// del fixture), EDITOR con su cldbid y sus grupos [9]. `test_mode = false`
/// (ver la desviación en la cabecera: con test_mode el planner estático
/// rechazaría la membresía del admin; la disciplina `[mcp-test]` se verifica
/// con los escaneos frescos).
fn guard_config(editor_cldbid: u32) -> GuardConfig {
    GuardConfig {
        protected_server_groups: vec![9],
        editor_cldbid,
        editor_groups: vec![9],
        identity_security_level: 8,
        test_mode: false,
        ..GuardConfig::default()
    }
}

/// Executor sobre la conexión viva: `inner` para el pre-snapshot y `admin`
/// (GuardedApi) para todo lo demás.
fn executor(api: &Arc<LiveServerApi>, editor_cldbid: u32) -> Executor<LiveServerApi> {
    let admin = Arc::new(GuardedApi::new(
        api.as_ref().clone(),
        guard_config(editor_cldbid),
    ));
    Executor::new(api.clone(), admin)
}

/// Props de los canales de prueba (permanentes).
fn permanent() -> ChannelProps {
    ChannelProps {
        flag_permanent: Some(true),
        ..ChannelProps::default()
    }
}

/// El plan del round-trip (hecho a mano, como lo haría una IA): grupo de
/// servidor con 4 permisos (dos exclusivos TeaSpeak) + canal raíz + hijo +
/// permiso del hijo + membresía del admin en el grupo nuevo.
fn forward_plan(editor_cldbid: u32, editor_nick: &str) -> ChangePlan {
    let steps = vec![
        stepf(
            0,
            PlanOp::CreateGroup {
                kind: GroupKind::Server,
                name: GRP.into(),
                type_: Some(1),
            },
            &format!("server group '{GRP}'"),
        ),
        stepf(
            1,
            PlanOp::SetGroupPerms {
                kind: GroupKind::Server,
                name: GRP.into(),
                perms: vec![
                    pe("b_playlist_create", PermValue::Bool(true)), // exclusivo TeaSpeak
                    pe("b_video_screen", PermValue::Bool(true)),    // exclusivo TeaSpeak
                    pe("i_client_talk_power", PermValue::Int(25)),
                    pe("b_client_is_priority_speaker", PermValue::Bool(true)),
                ],
            },
            &format!("server group '{GRP}' perms"),
        ),
        stepf(
            2,
            PlanOp::CreateChannel {
                path: ROOT.into(),
                parent_path: None,
                name: ROOT.into(),
                props: permanent(),
            },
            ROOT,
        ),
        stepf(
            3,
            PlanOp::CreateChannel {
                path: SUB.into(),
                parent_path: Some(ROOT.into()),
                name: "[mcp-test] 34 exec sub".into(),
                props: permanent(),
            },
            SUB,
        ),
        stepf(
            4,
            PlanOp::SetChannelPerms {
                path: SUB.into(),
                perms: vec![pe("i_channel_needed_join_power", PermValue::Int(10))],
            },
            SUB,
        ),
        stepf(
            5,
            PlanOp::AddGroupMember {
                sgid_name: GRP.into(),
                cldbid: editor_cldbid,
                nickname: editor_nick.to_owned(),
            },
            &format!("server group '{GRP}' member cldbid {editor_cldbid}"),
        ),
    ];
    ChangePlan {
        plan_id: "exec-live-forward".into(),
        plan_hash: "hand-made".into(),
        created_at: 0,
        steps,
        warnings: Vec::new(),
    }
}

/// El plan de RESTORE: `plan_from_diff(diff(S1, S0), current = S1)` con la
/// misma config de guards. Antes de planificar se RECORTA el diff al espacio
/// de ESTE arnés (`[mcp-test] 34`) y se excluyen los contadores de la vista
/// que `serveredit` no puede fijar:
/// * contadores (`clientsonline`/`channelsonline`): ver la desviación en la
///   cabecera del módulo;
/// * recorte propio: el fixture es COMPARTIDO por los arneses paralelos
///   (2.2/3.1/4.x corren contra el mismo server) y su churn entre S0 y S1 no
///   es restaurable por este plan — p. ej. los probes de la Fase 4 borran
///   sus clientes de la base entre medias y el diff los vería como «altas»
///   a devolver. Un restore REAL no lleva recorte (su snapshot es exclusivo
///   del perfil); aquí es disciplina de arnés compartido.
fn restore_plan(
    s1: &Snapshot,
    s0: &Snapshot,
    editor_cldbid: u32,
) -> Result<ChangePlan, bed_core::planner::PlanError> {
    let mut d = diff::diff(s1, s0);
    let excluded: Vec<String> = d
        .server
        .iter()
        .filter(|c| VIEW_COUNTERS.contains(&c.key.as_str()))
        .map(|c| c.key.clone())
        .collect();
    d.server
        .retain(|c| !VIEW_COUNTERS.contains(&c.key.as_str()));
    if !excluded.is_empty() {
        eprintln!("[restore] contadores de vista excluidos del plan: {excluded:?}");
    }
    let full = d.summary();
    d.channels.retain(|e| diff_key(e).contains(TEST));
    d.server_groups.retain(|e| diff_key(e).contains(TEST));
    d.channel_groups.retain(|e| diff_key(e).contains(TEST));
    d.client_perms.retain(|e| diff_key(e).contains(TEST));
    d.channel_client_perms
        .retain(|e| diff_key(e).contains(TEST));
    d.assignments
        .added
        .retain(|c| c.channel_path.contains(TEST));
    d.assignments
        .removed
        .retain(|c| c.channel_path.contains(TEST));
    eprintln!(
        "[restore] diff completo «{}» recortado al espacio propio: «{}»",
        full,
        d.summary()
    );
    plan_from_diff(&d, s1, &guard_config(editor_cldbid))
}

/// Clave estable de una entidad emparejada (Added/Removed/Changed).
fn diff_key<T>(e: &diff::EntityDiff<T>) -> &str {
    match e {
        diff::EntityDiff::Added { key, .. }
        | diff::EntityDiff::Removed { key, .. }
        | diff::EntityDiff::Changed { key, .. } => key,
    }
}

// ---------------------------------------------------------------------------
// (a) EL ROUND-TRIP de la aceptación: snapshot → cambios → restore → diff
// ---------------------------------------------------------------------------

#[tokio::test]
async fn executor_live_r1_roundtrip_snapshot_apply_restore_diff_clean() {
    if requisitos().is_none() {
        return;
    }
    let api = Arc::new(connect_admin().await);
    // Idempotencia: barrir restos de un run previo (duplicados → 4865).
    let swept = sweep_mcp_test(&api).await;
    if !swept.is_empty() {
        eprintln!("[r1] pre-sweep: {swept:?}");
    }
    let editor_cldbid = own_cldbid(&api).await;
    let editor_nick = editor_nickname();
    let executor = executor(&api, editor_cldbid);

    // (1)+(2) El pre-snapshot S0 es AUTOMÁTICO: apply lo captura y lo escribe
    //    en disco ANTES de ejecutar el primer paso.
    let snap_dir = std::env::temp_dir().join(format!("bed-core-exec-live-{}", std::process::id()));
    let s0_path = snap_dir.join("s0.json");
    let plan_fwd = forward_plan(editor_cldbid, &editor_nick);
    let fwd = executor.apply(&plan_fwd, Some(&s0_path)).await;

    // (3) Quirk del creador (queda DENTRO del último canal que crea): se
    //     saca al admin antes de capturar/restaurar.
    move_self_to_default(&api, default_cid(&api).await).await;
    let s1 = capture(&*api).await;

    // (4) RESTORE: S0 se RE-LEE del pre-snapshot en disco (prueba además la
    //     escritura atómica end-to-end) y el plan sale de plan_from_diff.
    let s0_text = std::fs::read_to_string(&s0_path);
    let plan_r = match (&fwd, &s1, &s0_text) {
        (Ok(_), Ok(s1), Ok(text)) => {
            let s0 = Snapshot::from_json(text).expect("S0 del pre-snapshot parsea");
            eprintln!(
                "[r1] pre-snapshot {} : {} canales, {} server_groups (estado ANTES)",
                s0_path.display(),
                s0.channels.len(),
                s0.server_groups.len()
            );
            Some(restore_plan(s1, &s0, editor_cldbid))
        }
        _ => None,
    };

    // Limpieza y cierre ANTES de los asserts (patrón 1.3): si algo falló a
    // mitad, el sweep deja el fixture limpio; el escaneo fresco lo cuenta.
    let rep_r = match &plan_r {
        Some(Ok(plan_r)) => {
            eprintln!("[r1] plan de RESTORE:\n{}", plan_r.render());
            let report = executor.apply(plan_r, None).await;
            Some(report)
        }
        _ => None,
    };
    move_self_to_default(&api, default_cid(&api).await).await;
    let swept_end = sweep_mcp_test(&api).await;
    let remaining = leftovers(&api).await;
    let s2 = capture(&*api).await;
    close(api.connection()).await;

    // ---- asserts (con la conexión ya cerrada) ----
    let fwd = fwd.expect("apply forward");
    assert!(fwd.failed.is_none(), "forward falló: {:?}", fwd.failed);
    assert_eq!(fwd.applied.len(), plan_fwd.steps.len());
    assert!(fwd.pending.is_empty());
    let created: Vec<(usize, u32)> = fwd
        .applied
        .iter()
        .filter(|a| !a.created_ids.is_empty())
        .map(|a| (a.id, a.created_ids[0].id))
        .collect();
    eprintln!(
        "[r1] forward applied: {:?}; created ids: {:?}",
        fwd.applied
            .iter()
            .map(|a| (a.id, a.op.as_str(), a.entity.as_str()))
            .collect::<Vec<_>>(),
        created
    );
    assert_eq!(
        created.len(),
        3,
        "grupo + root + sub devolvieron ids: {created:?}"
    );

    // (1) el pre-snapshot en disco es del estado ANTES: sin entidades de
    //     prueba y con el fixture.
    assert_eq!(fwd.pre_snapshot.as_deref(), Some(s0_path.as_path()));
    let s0 = Snapshot::from_json(&s0_text.expect("S0 leído")).expect("S0 parsea");
    assert!(
        s0.channels
            .iter()
            .all(|c| !c.name.contains(TEST) && !c.name.contains(GRP)),
        "S0 sin entidades de prueba"
    );
    assert!(s0.server_groups.iter().all(|g| !g.name.contains(TEST)));
    assert!(
        s0.channels
            .iter()
            .any(|c| c.props.flag_default == Some(true)),
        "S0 trae el canal por defecto del fixture"
    );
    let s1 = s1.expect("capture S1");
    assert!(
        s1.server_groups.iter().any(|g| g.name == GRP)
            && s1.channels.iter().any(|c| c.name == ROOT),
        "S1 refleja las entidades creadas"
    );

    // (4) el restore: TODOS los pasos aplicados y en orden del planner.
    let plan_r = plan_r
        .expect("hubo plan de restore")
        .expect("plan_from_diff");
    let rep_r = rep_r.expect("apply restore").expect("apply restore ok");
    assert!(rep_r.failed.is_none(), "restore falló: {:?}", rep_r.failed);
    assert_eq!(rep_r.applied.len(), plan_r.steps.len());
    assert!(rep_r.pending.is_empty());
    eprintln!(
        "[r1] restore applied: {:?}",
        rep_r
            .applied
            .iter()
            .map(|a| (a.id, a.op.as_str(), a.entity.as_str()))
            .collect::<Vec<_>>()
    );
    let pos = |pred: fn(&PlanOp) -> bool| {
        plan_r
            .steps
            .iter()
            .position(|s| pred(&s.op))
            .expect("paso en el plan de restore")
    };
    let member_rm = pos(|op| matches!(op, PlanOp::RemoveGroupMember { .. }));
    let group_rm = pos(|op| matches!(op, PlanOp::DeleteGroup { .. }));
    let sub_rm = pos(|op| matches!(op, PlanOp::DeleteChannel { path, .. } if path == SUB));
    let root_rm = pos(|op| matches!(op, PlanOp::DeleteChannel { path, .. } if path == ROOT));
    assert!(
        member_rm < group_rm,
        "quitar al miembro ANTES de borrar el grupo"
    );
    assert!(sub_rm < root_rm, "hijos borrados antes que padres");
    match &plan_r.steps[root_rm].op {
        PlanOp::DeleteChannel { force, .. } => {
            assert!(*force, "el root TIENE hijo en S1 ⇒ force=1 (planner)")
        }
        other => panic!("se esperaba DeleteChannel, got {other:?}"),
    }

    // (6) diff(S0, S2): SIN altas/bajas de canales ni grupos y SIN rastro
    //     del espacio de este arnés. Los Changed de ajustes/permisos que
    //     no son del test (ruido del fixture u otros arneses paralelos) se
    //     toleran y se imprimen como evidencia.
    let s2 = s2.expect("capture S2");
    let d02 = diff::diff(&s0, &s2);
    eprintln!(
        "[r1] diff(S0,S2): {} — detalle:\n{}",
        d02.summary(),
        d02.render(Lang::En)
    );
    // Las secciones tienen tipos de entidad distintos: se chequean por
    // separado con la MISMA regla (cero Added/Removed).
    let clean_channels = d02.channels.iter().all(|e| {
        !matches!(
            e,
            diff::EntityDiff::Added { .. } | diff::EntityDiff::Removed { .. }
        )
    });
    assert!(
        clean_channels,
        "diff(S0,S2).channels sin altas/bajas: {:?}",
        d02.channels
    );
    let clean_groups = |name: &str, section: &[diff::EntityDiff<diff::GroupData>]| {
        assert!(
            section.iter().all(|e| !matches!(
                e,
                diff::EntityDiff::Added { .. } | diff::EntityDiff::Removed { .. }
            )),
            "diff(S0,S2).{name} sin altas/bajas: {section:?}"
        );
    };
    clean_groups("server_groups", &d02.server_groups);
    clean_groups("channel_groups", &d02.channel_groups);
    let rendered = d02.render(Lang::En);
    assert!(
        !rendered.contains(TEST),
        "diff(S0,S2) sin rastro de {TEST}:\n{rendered}"
    );

    // (7) escaneo FRESCO final: cero entidades del espacio de este arnés.
    eprintln!(
        "[r1] barrido final (red de seguridad): {swept_end:?}; escaneo FRESCO: \
         canales={} server_groups={} channel_groups={} → restantes {TEST}: {remaining:?}",
        s2.channels.len(),
        s2.server_groups.len(),
        s2.channel_groups.len()
    );
    assert!(
        swept_end.is_empty(),
        "el restore se auto-limpió (el sweep no encontró nada): {swept_end:?}"
    );
    assert!(
        remaining.is_empty(),
        "escaneo fresco: cero {TEST} en canales+grupos+tokens+db: {remaining:?}"
    );
}

// ---------------------------------------------------------------------------
// (b) Semántica de fallo en vivo: parada en el primer error + reporte parcial
// ---------------------------------------------------------------------------

#[tokio::test]
async fn executor_live_r2_failure_stops_with_partial_report() {
    if requisitos().is_none() {
        return;
    }
    let api = Arc::new(connect_admin().await);
    let swept = sweep_mcp_test(&api).await;
    if !swept.is_empty() {
        eprintln!("[r2] pre-sweep: {swept:?}");
    }
    let editor_cldbid = own_cldbid(&api).await;
    const FAIL: &str = "[mcp-test] 34 exec fail";
    const GHOST: &str = "[mcp-test] 34 exec ghost";

    let plan = ChangePlan {
        plan_id: "exec-live-failure".into(),
        plan_hash: "hand-made".into(),
        created_at: 0,
        warnings: Vec::new(),
        steps: vec![
            stepf(
                0,
                PlanOp::CreateChannel {
                    path: FAIL.into(),
                    parent_path: None,
                    name: FAIL.into(),
                    props: permanent(),
                },
                FAIL,
            ),
            // El canal FANTASMA no existe: la resolución falla y DETIENE la
            // run con el reporte parcial (applied=[0], pending=[2]).
            stepf(
                1,
                PlanOp::EditChannel {
                    path: GHOST.into(),
                    props: ChannelProps {
                        topic: Some(format!("{TEST} nunca")),
                        ..ChannelProps::default()
                    },
                },
                &format!("channel '{GHOST}'"),
            ),
            stepf(
                2,
                PlanOp::CreateChannel {
                    path: "[mcp-test] 34 exec fail2".into(),
                    parent_path: None,
                    name: "[mcp-test] 34 exec fail2".into(),
                    props: permanent(),
                },
                "[mcp-test] 34 exec fail2",
            ),
        ],
    };

    let report = executor(&api, editor_cldbid)
        .apply(&plan, None)
        .await
        .expect("la run TERMINA con reporte parcial");

    // Limpieza ANTES de los asserts: sacar al admin (quirk del creador) y
    // borrar la entidad del paso 0; el escaneo fresco cuenta lo demás.
    move_self_to_default(&api, default_cid(&api).await).await;
    let created_cid = report
        .applied
        .first()
        .and_then(|a| a.created_ids.first())
        .map(|c| c.id);
    if let Some(cid) = created_cid {
        api.delete_channel(cid, true)
            .await
            .unwrap_or_else(|e| panic!("limpieza del canal del paso 0 (cid {cid}): {e}"));
    }
    let remaining = leftovers(&api).await;
    close(api.connection()).await;

    // ---- asserts (con la conexión ya cerrada) ----
    assert_eq!(
        report.applied.len(),
        1,
        "solo el paso 0: {:?}",
        report.applied
    );
    assert_eq!(report.applied[0].id, 0);
    assert_eq!(
        report.applied[0].created_ids.len(),
        1,
        "el cid creado quedó en el reporte"
    );
    let failed = report.failed.expect("el paso 1 detiene la run");
    assert_eq!(failed.id, 1);
    assert_eq!(failed.op, "edit_channel");
    assert!(
        failed.error.contains(GHOST) && failed.error.contains("cannot resolve channel"),
        "el error NOMBRA la entidad fantasma: {}",
        failed.error
    );
    assert_eq!(report.pending, vec![2], "el paso 2 nunca se intentó");
    eprintln!(
        "[r2] applied=[{:?}] failed={:?} pending={:?}; limpieza del paso 0 (cid \
         {created_cid:?}) ok y escaneo FRESCO limpio: {remaining:?}",
        report.applied[0].entity, failed.error, report.pending
    );
    assert!(
        remaining.is_empty(),
        "escaneo fresco: cero {TEST} en canales+grupos+tokens+db: {remaining:?}"
    );
}
