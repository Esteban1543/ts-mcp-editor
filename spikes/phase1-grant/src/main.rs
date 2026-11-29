//! Spike `phase1-grant` — FASE 0 del plan «probar quién puede dar rangos y
//! permisos» del Bot Edicion, contra el FIXTURE LOCAL de TeaSpeak 1.5.6
//! (servicio `teaspeak` de dev.compose.yml; JAMÁS contra el servidor real).
//!
//! Responde, con evidencia cruda del cable (`>` = cliente→server, `<` =
//! server→cliente, `\s` tal cual), las 8 preguntas que diseñan la Fase 3
//! (soporte «grant») y las acciones de rango de las probes:
//!
//! * `grant-io`    — 0.1 lectura de filas grant en los niveles que el server
//!   soporta, 0.2 qué haría HOY el camino de producción
//!   (`LiveServerApi::permissions` → `parse_perm_entries`), 0.3 escritura de
//!   la mitad grant (formato EXACTO por nivel), 0.4 borrado del grant
//!   (permid con bit vs permsid).
//! * `power-codes` — 0.5 códigos de error de rangos/permisos denegados
//!   (¿2568? ¿qué `failed_permid`?), 0.6 self vs other
//!   (`i_server_group_self_add_power` vs `i_group_member_add_power`), 0.8 el
//!   par de poderes que rige member-add en este server.
//! * `cleanup`     — 0.7 semántica de `clientdbdelete` (qué queda tras
//!   borrar la fila de DB) y barrido final de TODO `[mcp-test]` con
//!   verificación CERO.
//!
//! ARNÉS: el de los tests live (`probe_actions_live.rs` /
//! `probe_scenario_live.rs`): admin con la identidad enrolada del perfil
//! `local` (`BedConnection` + `LiveServerApi`), `GuardedApi` en `test_mode`
//! (G5) y probes con `ProbeManager::spawn` para el lado de bajo poder. Los
//! comandos crudos (mitades grant, poderes de rango) van por
//! `BedConnection::exec_lines` (admin) y `Probe::exec` (probe).
//!
//! DISCIPLINA (dura, patrón del modo caps de phase0): toda entidad creada
//! lleva prefijo `[mcp-test]`; al final se barre TODO y se VERIFICA con
//! listados frescos (canales, grupos de server, grupos de canal, filas de la
//! base de clientes) que queda CERO — el spike sale ≠ 0 si queda algo.
//!
//! Secretos: la master key sólo se usa para descifrar la identidad del
//! perfil (dentro del programa); NUNCA se imprime ni se loguea material de
//! identidades ni tokens.
//!
//! NO es código de producción: es evidencia para el diseño.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use bed_conn::codec::{CommandBuilder, Part, escape_value};
use bed_conn::connection::{BedConnection, ConnectParams, ExecLine};
use bed_conn::error::TsError;
use bed_conn::identity::{self, Identity};
use bed_conn::secrets::AgeFileStore;

use bed_core::api::{ApiError, ServerApi};
use bed_core::guards::{GuardConfig, GuardedApi};
use bed_core::live::LiveServerApi;
use bed_core::model::{GroupKind, PermEntry, PermTarget, PermValue};
use bed_core::probe::{Probe, ProbeError, ProbeManager, ProbeParams};

mod cleanup;
mod grant_io;
mod grant_synth;
mod power_codes;

/// Dirección del fixture (servicio `teaspeak` de dev.compose.yml).
pub(crate) const ADDRESS_DEFAULT: &str = "teaspeak:9987";
/// Env con la passphrase age (env_file del compose).
const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
/// Env opcional que reubica el directorio de datos (igual que la CLI 1.6).
const DATA_DIR_ENV: &str = "BOT_EDICION_DATA_DIR";
/// Perfil enrolado como admin en el fixture local.
const PROFILE: &str = "local";
/// Prefijo de TODA entidad que crea este spike (G5).
pub(crate) const TEST: &str = "[mcp-test]";
/// Apodo del EDITOR por defecto si profiles.toml no está (D9).
const DEFAULT_NICKNAME_PREFIX: &str = "Bot Edicion";
/// Grupo protegido real del fixture (Server Admin, sgid 9) para el G4/G2.
const PROTECTED_SGID: u32 = 9;
/// Grupo Guest NORMAL del fixture (sgid 11): preparación idempotente que
/// sube `i_client_max_clones_ip` (el valor QUEDA persistido en el fixture).
const GUEST_SGID: u32 = 11;
const GUEST_CLONE_LIMIT: i64 = 10;
/// Plazo de comando (igual que 1.3 y los tests live).
pub(crate) const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
/// Pausa antes de conectar el admin (asentamiento de clones del server).
const CONNECT_SETTLE: Duration = Duration::from_secs(2);
/// Reintentos de conexión ante 530/521 (patrón 1.3).
const RETRY_ATTEMPTS: usize = 8;
const RETRY_PAUSE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    GrantIo,
    GrantSynth,
    PowerCodes,
    Cleanup,
}

impl Mode {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "grant-io" => Ok(Self::GrantIo),
            "grant-synth" => Ok(Self::GrantSynth),
            "power-codes" => Ok(Self::PowerCodes),
            "cleanup" => Ok(Self::Cleanup),
            _ => Err(format!(
                "subcomando desconocido: {s} (usa grant-io|grant-synth|power-codes|cleanup)"
            )),
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::GrantIo => "grant-io",
            Self::GrantSynth => "grant-synth",
            Self::PowerCodes => "power-codes",
            Self::Cleanup => "cleanup",
        }
    }
}

const USAGE: &str =
    "uso: phase1-grant <grant-io|grant-synth|power-codes|cleanup> [--address HOST:PORT] [--stay SEGUNDOS]

grant-io      0.1–0.4: filas grant (bit 0x8000) — lectura en los 5 niveles,
              camino de producción actual (parse_perm_entries), escritura y
              borrado de la mitad grant (formato EXACTO que funciona).
grant-synth   E1–E5 (segunda tanda): permidgetbyname con nombres sintéticos,
              escritura del grant POR NOMBRE (i_needed_modify_power_*),
              servergroupcopy desde Server Admin (¿hereda grants?), borrado
              de UN grant concreto y enforcement per-permiso vs global.
power-codes   0.5–0.6 y 0.8: códigos 2568/failed_permid de las acciones de
              rango denegadas, self vs other, y el par de poderes que rige
              member-add (con 2 probes de bajo poder).
cleanup       0.7: semántica de clientdbdelete (qué queda: grupos de server,
              clientpermlist, asignación de grupo de canal) + barrido final
              de TODO [mcp-test] con verificación CERO.

--address     default: teaspeak:9987 (SOLO el fixture local)
--stay        segundos con la conexión admin abierta tras el run (default 0)

RUST_LOG controla el nivel de logs de las capas bed-conn/bed-core (default
warn). La evidencia cruda del cable se imprime SIEMPRE por stdout.";

fn parse_args() -> Result<(Mode, String, u64), String> {
    let mut it = std::env::args().skip(1);
    let mut mode = None;
    let mut address = ADDRESS_DEFAULT.to_owned();
    let mut stay = 0u64;
    while let Some(arg) = it.next() {
        let mut value = || {
            it.next()
                .ok_or_else(|| format!("el argumento {arg} necesita un valor"))
        };
        match arg.as_str() {
            "--address" => address = value()?,
            "--stay" => {
                stay = value()?
                    .parse()
                    .map_err(|e| format!("--stay inválido: {e}"))?
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other if mode.is_none() => mode = Some(Mode::parse(other)?),
            other => return Err(format!("argumento desconocido: {other}\n{USAGE}")),
        }
    }
    let mode = mode.ok_or_else(|| format!("falta el subcomando\n{USAGE}"))?;
    Ok((mode, address, stay))
}

fn main() -> ExitCode {
    let filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let (mode, address, stay) = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: no se pudo crear el runtime tokio: {e}");
            return ExitCode::FAILURE;
        }
    };

    let result = runtime.block_on(run(mode, address, stay));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Contexto compartido de un run: admin (cruda + guardada) y gestor de
/// probes. `manager_state` se borra al cerrar.
pub(crate) struct Ctx {
    /// Dirección del fixture (`teaspeak:9987`) para conexiones extra.
    pub(crate) address: String,
    /// API admin CRUDA (comandos crudos: mitades grant, poderes, listados).
    pub(crate) api: LiveServerApi,
    /// La MISMA API con guards G1–G5 en test_mode (G5): escrituras por el
    /// camino de producción.
    pub(crate) admin: Arc<GuardedApi<LiveServerApi>>,
    /// Gestor de probes (lado de bajo poder).
    pub(crate) manager: ProbeManager<LiveServerApi>,
    /// Archivo de estado del gestor (temporal; se borra al cerrar).
    pub(crate) manager_state: PathBuf,
}

async fn run(mode: Mode, address: String, stay: u64) -> Result<(), String> {
    if std::env::var(MASTER_KEY_ENV)
        .map(|v| v.trim().is_empty())
        .unwrap_or(true)
    {
        return Err(format!(
            "{MASTER_KEY_ENV} no está definida: el spike necesita descifrar la identidad \
             del perfil {PROFILE} (env_file del compose)"
        ));
    }
    println!(
        "== phase1-grant modo={} address={address} (SOLO fixture local) ==",
        mode.name()
    );

    let api = connect_admin(&address).await?;
    preparar_limite_clones_guest(&api).await;
    let admin = guarded_admin(&api).await;
    let (manager, manager_state) = manager_for(admin.clone(), &address, mode.name());
    let ctx = Ctx {
        address,
        api,
        admin,
        manager,
        manager_state,
    };

    let result = match mode {
        Mode::GrantIo => grant_io::run(&ctx).await,
        Mode::GrantSynth => grant_synth::run(&ctx).await,
        Mode::PowerCodes => power_codes::run(&ctx).await,
        Mode::Cleanup => cleanup::run(&ctx).await,
    };

    // --stay: ventana con la conexión abierta para inspección manual.
    if stay > 0 {
        println!("[stay] conexión abierta {stay} s para inspección…");
        tokio::time::sleep(Duration::from_secs(stay)).await;
    }

    // Cierre del admin + estado del gestor (el resultado del modo manda).
    if let Err(e) = ctx.api.connection().disconnect().await {
        eprintln!("[spike] WARN cierre del admin: {e}");
    }
    let _ = std::fs::remove_file(&ctx.manager_state);
    result?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers de entorno, identidad y conexión (replicado inline de los tests
// live: bed-core no puede depender del crate bin, y el spike tampoco usa un
// arnés compartido más allá de este fichero).
// ---------------------------------------------------------------------------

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
    let key = std::env::var(MASTER_KEY_ENV).expect("run ya validó la env");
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
pub(crate) async fn connect_with_retries(params: ConnectParams) -> Result<BedConnection, String> {
    let mut last = String::from("sin intentos");
    for attempt in 1..=RETRY_ATTEMPTS {
        match BedConnection::connect(params.clone()).await {
            Ok(con) => return Ok(con),
            Err(e) => last = e.to_string(),
        }
        eprintln!("  intento {attempt}/{RETRY_ATTEMPTS} de conexión falló: {last}");
        if attempt < RETRY_ATTEMPTS {
            tokio::time::sleep(RETRY_PAUSE).await;
        }
    }
    Err(format!(
        "connect no logró conexión tras {RETRY_ATTEMPTS} intentos: {last}"
    ))
}

/// Conecta el EDITOR (perfil `local`) como `LiveServerApi`.
async fn connect_admin(address: &str) -> Result<LiveServerApi, String> {
    tokio::time::sleep(CONNECT_SETTLE).await;
    let params = ConnectParams::new(address, editor_nickname(), load_local_identity())
        .command_timeout(COMMAND_TIMEOUT);
    let con = connect_with_retries(params).await?;
    println!(
        "[admin] conectado como {} (server según Book: {} [{}])",
        editor_nickname(),
        con.book_snapshot().server.name,
        con.book_snapshot().server.version,
    );
    Ok(LiveServerApi::new(Arc::new(con)))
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

/// Gestor de probes con archivo de estado único por run (fuera de `.data`).
fn manager_for(
    admin: Arc<GuardedApi<LiveServerApi>>,
    address: &str,
    tag: &str,
) -> (ProbeManager<LiveServerApi>, PathBuf) {
    let mut params = ProbeParams::new(address, TEST);
    params.command_timeout = COMMAND_TIMEOUT;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("reloj del sistema")
        .as_nanos();
    params.state_path = std::env::temp_dir().join(format!("phase1-grant-{tag}-{nanos}.json"));
    let state_path = params.state_path.clone();
    (ProbeManager::new(admin, params), state_path)
}

/// Preparación del FIXTURE (infraestructura, API cruda antes de envolver en
/// guards): sube `i_client_max_clones_ip` del Guest. Idempotente (los tests
/// live ya lo subieron; el valor QUEDA persistido en el fixture).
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

// ---------------------------------------------------------------------------
// Evidencia cruda del cable (`>` / `<` con `\s` tal cual)
// ---------------------------------------------------------------------------

/// Normaliza un permsid como hace la producción (quita U+0332 del modo ts3
/// y recorta; `live.rs::norm_perm`).
pub(crate) fn norm_perm(name: &str) -> String {
    name.chars()
        .filter(|&c| c != '\u{332}')
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Reconstruye la línea cruda de una respuesta parseada. La tabla de
/// escapes es canónica y mínima, así que re-escapar los valores reproduce
/// los bytes que viajaron (`\s` incluido).
pub(crate) fn render_line(name: &str, parts: &[Part]) -> String {
    let mut out = String::new();
    if !name.is_empty() {
        out.push_str(name);
    }
    for (idx, part) in parts.iter().enumerate() {
        // Nombre↔primera parte y parte↔parte se separan igual que en el
        // cable: UN espacio tras el nombre, `|` crudo entre partes.
        if idx == 0 {
            if !out.is_empty() {
                out.push(' ');
            }
        } else {
            out.push('|');
        }
        let mut wrote = false;
        for (k, v) in &part.fields {
            if wrote {
                out.push(' ');
            }
            wrote = true;
            out.push_str(k);
            out.push('=');
            out.push_str(&escape_value(v));
        }
        for f in &part.flags {
            if wrote {
                out.push(' ');
            }
            wrote = true;
            out.push_str(f);
        }
    }
    out
}

/// Reconstruye la línea `error id=…` cruda desde el `TsError` tipado (los
/// campos exactos que el server envió; el actor sólo conserva el tipado).
pub(crate) fn render_error(e: &TsError) -> String {
    match e {
        TsError::InsufficientPermissions {
            id,
            failed_permid,
            msg,
        } => {
            let perm = failed_permid
                .map(|p| format!(" failed_permid={p}"))
                .unwrap_or_default();
            format!("error id={id} msg={}{perm}", escape_value(msg))
        }
        TsError::Empty { msg } => format!("error id=1281 msg={}", escape_value(msg)),
        TsError::TooManyClones { extra_msg } => format!(
            "error id=521 msg=too\\smany\\sclones{}",
            extra_msg
                .as_deref()
                .map(|x| format!(" extra_msg={}", escape_value(x)))
                .unwrap_or_default()
        ),
        TsError::Command { id, msg, extra_msg } => format!(
            "error id={id} msg={}{extra}",
            escape_value(msg),
            extra = extra_msg
                .as_deref()
                .map(|x| format!(" extra_msg={}", escape_value(x)))
                .unwrap_or_default()
        ),
        other => format!("<error de cliente, sin línea cruda: {other}>"),
    }
}

/// Comando crudo por la conexión ADMIN con evidencia cruda: imprime `>`
/// (bytes exactos de salida), `<` por cada línea de respuesta (reconstruida
/// canónicamente) y el `error` de cierre. Devuelve las líneas CON identidad
/// (`(nombre, partes)`, hallazgo 2 de live.rs).
pub(crate) async fn exec_raw(
    con: &BedConnection,
    cmd: CommandBuilder,
) -> Result<Vec<ExecLine>, TsError> {
    println!("> {}", cmd.to_line());
    match con.exec_lines(&cmd).await {
        Ok(lines) => {
            for (name, parts) in &lines {
                println!("< {}", render_line(name, parts));
            }
            println!("< error id=0 msg=ok");
            Ok(lines)
        }
        Err(e) => {
            println!("< {}", render_error(&e));
            Err(e)
        }
    }
}

/// Comando crudo por la CONEXIÓN PROPIA de una probe (`Probe::exec`), con
/// la misma evidencia. Las partes llegan aplanadas (sin nombre de línea).
pub(crate) async fn probe_exec(
    probe: &Probe,
    cmd: CommandBuilder,
) -> Result<Vec<Part>, ProbeError> {
    println!("> [probe {}] {}", probe.nickname, cmd.to_line());
    match probe.exec(&cmd).await {
        Ok(parts) => {
            for part in &parts {
                println!("< [probe] {}", render_line("", std::slice::from_ref(part)));
            }
            println!("< error id=0 msg=ok");
            Ok(parts)
        }
        Err(e) => {
            println!("< [probe] {}", render_probe_error(&e));
            Err(e)
        }
    }
}

/// Línea `error` cruda desde un [`ProbeError`] (sólo `Api(Server(ts))`
/// conserva los campos del cable; el resto son errores propios).
pub(crate) fn render_probe_error(e: &ProbeError) -> String {
    match e {
        ProbeError::Api(ApiError::Server(ts)) => render_error(ts),
        other => format!("<error propio: {other}>"),
    }
}

/// Intento de probe con PACING y UN reintento tras 5 s si llega 3331: el
/// antiflood de TeaSpeak SÍ cuenta los comandos DENEGADOS (una ráfaga de
/// denegaciones → `3331 flood ban` breve; caps 0.4 solo lo vio con
/// aprobados).
pub(crate) async fn patient_exec(
    probe: &Probe,
    cmd: CommandBuilder,
) -> Result<Vec<Part>, ProbeError> {
    tokio::time::sleep(Duration::from_millis(1200)).await;
    match probe_exec(probe, cmd.clone()).await {
        Err(ProbeError::Api(ApiError::Server(TsError::Command { id: 3331, .. }))) => {
            println!("[probe] 3331 flood ban breve: se espera 5 s y se reintenta UNA vez");
            tokio::time::sleep(Duration::from_secs(5)).await;
            probe_exec(probe, cmd).await
        }
        other => other,
    }
}

/// Imprime las filas de un overview cuyo `p` (crudo, con o sin bit 0x8000)
/// corresponde al permiso `id`. Devuelve cuántas imprimió.
pub(crate) fn print_overview_matches(parts: &[Part], id: u32, who: &str) -> usize {
    let mut shown = 0usize;
    for part in parts {
        let Some(raw) = part.get("p").and_then(|v| v.parse::<u32>().ok()) else {
            continue;
        };
        if raw & !0x8000 != id {
            continue;
        }
        shown += 1;
        println!(
            "   [{who}] t={} id1={} id2={} p={} v={} n={} s={}{}",
            part.get("t").unwrap_or("?"),
            part.get("id1").unwrap_or("?"),
            part.get("id2").unwrap_or("?"),
            raw,
            part.get("v").unwrap_or("?"),
            part.get("n").unwrap_or("?"),
            part.get("s").unwrap_or("?"),
            if raw & 0x8000 != 0 {
                format!("  ← ¡BIT 0x8000! (mitad grant del id {})", raw & !0x8000)
            } else {
                String::new()
            },
        );
    }
    shown
}

/// `permoverview` VISTA PROPIA de una probe (la vista de sí misma no exige
/// permisos sobre terceros; exige `b_client_permissionoverview_own`). Va
/// por `Probe::exec` SIN la impresión de evidencia (el server devuelve
/// TODAS sus filas, cientos de partes); aquí se imprimen sólo las de este
/// permiso.
pub(crate) async fn probe_overview(probe: &Probe, cid: u32, perm_name: &str, id: u32) {
    let cmd = CommandBuilder::new("permoverview")
        .arg("cid", cid)
        .arg("cldbid", probe.cldbid)
        .arg("permsid", perm_name);
    match probe.exec(&cmd).await {
        Ok(parts) => {
            let shown = print_overview_matches(&parts, id, "probe vista propia");
            if shown == 0 {
                println!(
                    "   [probe vista propia] SIN filas para {perm_name} (permid {id}) \
                     entre {} partes recibidas",
                    parts.len()
                );
            }
        }
        Err(e) => println!(
            "   ERROR permoverview de la probe: {}",
            render_probe_error(&e)
        ),
    }
}

/// Un permiso por nombre (D6): entrada de escritura rápida.
pub(crate) fn entry(name: &str, value: i64) -> PermEntry {
    PermEntry {
        name: name.to_owned(),
        id: None,
        value: PermValue::Int(value),
        negated: false,
        skip: false,
    }
}

/// cid del canal por defecto del fixture (para permoverview).
pub(crate) async fn default_channel_cid(api: &LiveServerApi) -> Result<u32, String> {
    api.channels()
        .await
        .map_err(|e| format!("channels: {e}"))?
        .iter()
        .find(|c| c.props.flag_default == Some(true))
        .map(|c| c.cid)
        .ok_or_else(|| "el fixture no trae canal por defecto".to_owned())
}

/// Mapa permid → nombre desde `permissionlist` (resolución de
/// `failed_permid`, misma vía que las acciones de 4.2).
pub(crate) async fn perm_names(api: &LiveServerApi) -> Result<HashMap<u32, String>, String> {
    let list = api
        .permission_list()
        .await
        .map_err(|e| format!("permissionlist: {e}"))?;
    let mut map = HashMap::new();
    for p in list {
        map.insert(p.id, norm_perm(&p.name));
    }
    Ok(map)
}

/// Describe un `failed_permid` crudo: id, si trae el bit de grant 0x8000 y
/// el nombre resuelto.
pub(crate) fn describe_permid(raw: u32, names: &HashMap<u32, String>) -> String {
    let grant = raw & 0x8000 != 0;
    let base = raw & !0x8000;
    let name = match names.get(&base) {
        Some(n) => n.as_str(),
        None => "SIN NOMBRE en permissionlist",
    };
    format!(
        "{raw} (bit 0x8000={} → id base {base}, nombre='{name}')",
        if grant { "1" } else { "0" }
    )
}

/// Describe un veredicto de denegación de probe con el permiso resuelto.
pub(crate) fn describe_denial(e: &ProbeError, names: &HashMap<u32, String>) -> String {
    match e {
        ProbeError::Api(ApiError::Server(TsError::InsufficientPermissions {
            id,
            failed_permid,
            ..
        })) => match failed_permid {
            Some(p) => format!(
                "id={id} DENIED failed_permid={}",
                describe_permid(*p, names)
            ),
            None => format!("id={id} DENIED sin failed_permid"),
        },
        ProbeError::Api(ApiError::Server(ts)) => {
            format!("DENIED (id {:?}): {}", ts.raw_id(), render_error(ts))
        }
        other => format!("ERROR propio: {other}"),
    }
}

// ---------------------------------------------------------------------------
// Disciplina: barrido y verificación CERO de `[mcp-test]`
// ---------------------------------------------------------------------------

/// Filas de la base de clientes: (cldbid, nickname). Dos intentos de
/// sintaxis (el server puede rechazar `start/duration`).
async fn client_db_rows(api: &LiveServerApi) -> Vec<(u32, String)> {
    let con = api.connection();
    let attempts = [
        CommandBuilder::new("clientdblist")
            .arg("start", 0)
            .arg("duration", 200),
        CommandBuilder::new("clientdblist"),
    ];
    for cmd in attempts {
        if let Ok(lines) = con.exec_lines(&cmd).await {
            let mut rows = Vec::new();
            for (_, parts) in &lines {
                for part in parts {
                    if let (Some(cldbid), Some(nick)) = (
                        part.get("cldbid").and_then(|v| v.parse().ok()),
                        part.get("client_nickname"),
                    ) {
                        rows.push((cldbid, nick.to_owned()));
                    }
                }
            }
            return rows;
        }
    }
    eprintln!("[sweep] WARN clientdblist no respondió: sin escaneo de filas de DB");
    Vec::new()
}

/// Escaneo FRESCO: TODAS las entidades `[mcp-test]` vivas (canales, grupos
/// de server, grupos de canal, filas de la base de clientes).
pub(crate) async fn scan_leftovers(ctx: &Ctx) -> Vec<String> {
    let mut found = Vec::new();
    if let Ok(channels) = ctx.api.channels().await {
        for c in channels.iter().filter(|c| c.name.contains(TEST)) {
            found.push(format!("canal cid={} «{}»", c.cid, c.name));
        }
    }
    if let Ok(groups) = ctx.api.server_groups().await {
        for g in groups.iter().filter(|g| g.name.contains(TEST)) {
            found.push(format!("grupo de server sgid={} «{}»", g.id, g.name));
        }
    }
    if let Ok(groups) = ctx.api.channel_groups().await {
        for g in groups.iter().filter(|g| g.name.contains(TEST)) {
            found.push(format!("grupo de canal cgid={} «{}»", g.id, g.name));
        }
    }
    for (cldbid, nick) in client_db_rows(&ctx.api).await {
        if nick.contains(TEST) {
            found.push(format!("cliente cldbid={cldbid} «{nick}»"));
        }
    }
    found
}

/// Barrido de TODO `[mcp-test]` (canales force, grupos force, filas de DB).
/// Best-effort por entidad: los fallos se anotan y el escaneo final decide.
pub(crate) async fn sweep_leftovers(ctx: &Ctx) {
    if let Ok(channels) = ctx.api.channels().await {
        for c in channels.iter().filter(|c| c.name.contains(TEST)) {
            if let Err(e) = ctx.api.delete_channel(c.cid, true).await {
                eprintln!("[sweep] WARN canal {}: {e}", c.name);
            }
        }
    }
    if let Ok(groups) = ctx.api.server_groups().await {
        for g in groups.iter().filter(|g| g.name.contains(TEST)) {
            if let Err(e) = ctx.api.delete_group(GroupKind::Server, g.id, true).await {
                eprintln!("[sweep] WARN grupo de server {}: {e}", g.name);
            }
        }
    }
    if let Ok(groups) = ctx.api.channel_groups().await {
        for g in groups.iter().filter(|g| g.name.contains(TEST)) {
            if let Err(e) = ctx.api.delete_group(GroupKind::Channel, g.id, true).await {
                eprintln!("[sweep] WARN grupo de canal {}: {e}", g.name);
            }
        }
    }
    for (cldbid, nick) in client_db_rows(&ctx.api).await {
        if nick.contains(TEST)
            && let Err(e) = ctx.admin.client_db_delete(cldbid).await
        {
            eprintln!("[sweep] WARN fila de DB {cldbid} («{nick}»): {e}");
        }
    }
}

/// Verificación final (patrón caps de phase0): barrido + escaneo fresco con
/// reintentos; `Err` con el listado si algo sobrevive (el spike sale ≠ 0).
pub(crate) async fn sweep_and_verify(ctx: &Ctx) -> Result<(), String> {
    for attempt in 1..=3 {
        sweep_leftovers(ctx).await;
        let leftovers = scan_leftovers(ctx).await;
        if leftovers.is_empty() {
            println!(
                "== verificación final: CERO entidades [{TEST}] (canales, grupos de \
                 server, grupos de canal, filas de DB) =="
            );
            return Ok(());
        }
        eprintln!(
            "[sweep] intento {attempt}: sobreviven {} entidades; se repite el barrido",
            leftovers.len()
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    Err(format!(
        "la limpieza NO dejó el fixture limpio; restos: {:?}",
        scan_leftovers(ctx).await
    ))
}

#[cfg(test)]
mod tests {
    use super::{render_error, render_line};
    use bed_conn::codec::{Part, parse_command};
    use bed_conn::error::TsError;

    #[test]
    fn render_line_reproduce_el_wire() {
        // Línea real de un *permlist -permsid (espacios escapados tal cual).
        let line = "notifyservergrouppermlist permsid=i_client_talk_power permid=137 \
                    permvalue=50 permnegated=0 permskip=0";
        let parsed = parse_command(line).unwrap();
        assert_eq!(render_line(&parsed.name, &parsed.parts), line);

        // Multiparte con `|` y valores con espacios.
        let line = "notifyservergroupsbyclientid name=Server\\sAdmin sgid=9 \
                    cldbid=4|name=[mcp-test]\\sp1\\ssgrp sgid=32775 cldbid=4";
        let parsed = parse_command(line).unwrap();
        assert_eq!(render_line(&parsed.name, &parsed.parts), line);
    }

    #[test]
    fn render_line_respuesta_sin_nombre_y_flags() {
        let line = "version=1.5.6 build=1622030009 platform=Linux";
        let parsed = parse_command(line).unwrap();
        assert_eq!(render_line(&parsed.name, &parsed.parts), line);

        let part = Part {
            fields: vec![("cid".to_owned(), "6".to_owned())],
            flags: vec!["-permsid".to_owned()],
        };
        assert_eq!(render_line("", &[part]), "cid=6 -permsid");
    }

    #[test]
    fn render_error_formatos_del_cable() {
        let e = TsError::InsufficientPermissions {
            id: 2568,
            failed_permid: Some(83),
            msg: "insufficient client permissions".into(),
        };
        assert_eq!(
            render_error(&e),
            "error id=2568 msg=insufficient\\sclient\\spermissions failed_permid=83"
        );
        let e = TsError::Empty {
            msg: "sql empty result set".into(),
        };
        assert_eq!(
            render_error(&e),
            "error id=1281 msg=sql\\sempty\\sresult\\sset"
        );
        let e = TsError::Command {
            id: 1538,
            msg: "invalid parameter".into(),
            extra_msg: Some("virtualserver_name".into()),
        };
        assert_eq!(
            render_error(&e),
            "error id=1538 msg=invalid\\sparameter extra_msg=virtualserver_name"
        );
    }
}
