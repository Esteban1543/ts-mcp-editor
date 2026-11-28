//! Herramientas de conexión (ola 2 de 0.3.0): `server_connect` y
//! `server_disconnect` — el MCP puede conectarse a CUALQUIER servidor
//! TeaSpeak desde una tool, y el bot puede SALIRSE del TS3 al terminar.
//!
//! # server_connect: los TRES caminos (decisión PURA en [`decide_connect`])
//!
//! 1. **Ya conectado a ese host:port** → respuesta IDEMPOTENTE: no se
//!    re-enrola ni se reconecta (el peek es
//!    [`ProfileManager::current_if_connected`], que JAMÁS fuerza la
//!    conexión perezosa D8).
//! 2. **Servidor conocido** (un perfil EN MEMORIA casa host:port) →
//!    reutiliza su identidad enrolada: `set_current` +
//!    `current_connected()` (reconecta sola si el idle la había cerrado).
//!    Una `privilege_key` que llegara aquí NO se consume (nota en el
//!    output) y un `name` distinto al del perfil existente es ERROR
//!    visible. **0.3.1**: el diseño asumía que un servidor conocido
//!    conserva siempre el acceso — FALSO tras un reset/reinicio (el bot
//!    vuelve a entrar como guest y todas las tools fallan por permisos).
//!    Ahora [`access_lost`] detecta la pérdida (perfiles con grupos
//!    protegidos persistidos cuya intersección con los grupos VIVOS del
//!    bot es vacía) en los DOS caminos con conexión (Already y Reuse):
//!    con key NUEVA se RE-ENROLA el perfil existente con la MISMA
//!    identidad ([`reenroll_profile`] — `enroll_core` es la única fuente
//!    que escribe el perfil); sin key se conecta como guest con un aviso
//!    accionable en la nota. Y si la conexión con guard NI SIQUIERA se
//!    puede preparar (el síntoma REAL del reset: el Guest del server no
//!    tiene el `servergrouplist` que la unión G2 exige → 2568), la key
//!    re-enrola igual (el core trabaja a nivel guest) y sin key el error
//!    lleva la misma guía.
//! 3. **Servidor nuevo** (nadie casa host:port) → exige `privilege_key` de
//!    un solo uso (el dueño la genera con `token_create` desde otro
//!    admin/serveradmin), identidad FRESCA
//!    (`bed_conn::identity::create()`), [`enroll_core`] silencioso,
//!    recarga del mapa vivo ([`ProfileManager::reload_profiles`]; el
//!    núcleo — bajo el cerrojo de persistencia de perfiles, MAJOR 2 — es la
//!    ÚNICA fuente que escribe el perfil) y conexión. El prefijo de
//!    nickname se valida ANTES de tocar la red ([`validate_nickname_prefix`],
//!    MAJOR 3), también en el camino REUTILIZAR si llega uno.
//!
//! Si al llamar había OTRA conexión viva (perfil distinto), se desconecta
//! ANTES (`disconnect_current("switch")`, best-effort: el fallo del cierre
//! NO es fatal y se reporta en el output como nota + reporte).
//!
//! # La privilege key es SECRETO de un solo uso (D7)
//!
//! Su valor JAMÁS se imprime, loguea, guarda o devuelve: no existe campo
//! para ella en el output ni en el EnrollOutcome, y los arguments del
//! evento de auditoría son SOLO `{host, port, profile, name}` — ver
//! [`connect_audit_arguments`] (testeado con canario).
//!
//! # Auditoría (con conexión; documentado el camino sin ella)
//!
//! `server_connect` registra el evento al FINAL, sobre el
//! `ConnectedProfile` resultante (el audit log pertenece al perfil
//! conectado). Si todo falló ANTES de conectar no hay dónde escribir el
//! evento: el error ya llega a la IA como ToolError visible (y el
//! `profiles.toml` no se toca — `enroll_core` sólo persiste al final).
//! `server_disconnect` SÍ puede auditar siempre que haya perfil actual:
//! toma el `ConnectedProfile` ANTES de cerrar; sin conexión escribe el
//! evento `{connected:false}` abriendo el `audit.jsonl` del perfil actual
//! directamente ([`audit_disconnect_without_connection`]); sin perfil
//! actual no hay dónde escribirlo (no existe evento).
//!
//! # Cobertura offline/live
//!
//! La lógica PURA (nombre auto `srv-<host>`, decisión de camino,
//! colisiones de nombre, arguments de auditoría, etiquetas de modo) se
//! testea offline aquí inline, y las tools SIN red (`server_connect`
//! fallando antes de tocar la red, `server_disconnect` sin conexión) se
//! ejercitan sobre un [`BotServer`] real sin conectar. TODO lo que
//! necesita red real (enrolamiento, reconexión, switch con conexión viva,
//! persistencia tras idle) es cobertura LIVE de la ola siguiente — no hay
//! fakes de `BedConnection` por diseño (ver `tests/lifecycle_offline.rs`).

use std::sync::Arc;

use bed_conn::connection::ClientMode as ConnClientMode;
use bed_core::audit::{AuditEvent, AuditLog, AuditOutcome, now_unix};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars::{self, JsonSchema};
use rmcp::{Json, tool, tool_router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::data;
use crate::enroll::{EnrollOutcome, enroll_core, validate_nickname_prefix};
use crate::error::CliError;
use crate::profiles;
use crate::server::{BotServer, ConnectedProfile, ProfileManager};
use crate::tools::ToolCtx;
use crate::tools::ToolError;
use crate::tools::changes::audit_event;

/// Puerto por defecto del protocolo TS3/TeaSpeak.
const DEFAULT_PORT: u16 = 9987;

/// Nota cuando el cierre del perfil previo (switch) falla: NO es fatal.
const SWITCH_FAILED_NOTE: &str = "previous profile close failed (non-fatal) / \
     el cierre del perfil previo falló (no es fatal)";

/// Nota de `server_disconnect` cuando SÍ había conexión y se cerró.
const NOTE_DISCONNECTED: &str = "connection CLOSED: the bot left the server; ANY following \
     tool reconnects automatically (no need to call server_connect again for the same \
     server; after 60 s idle the bot also disconnects by itself) / conexión CERRADA: el \
     bot salió del servidor; CUALQUIER tool posterior RECONECTA sola (no hay que volver \
     a llamar server_connect para el mismo servidor; tras 60 s sin uso también se \
     desconecta solo)";

/// Nota cuando no había nada conectado.
const NOTE_NOTHING: &str = "nothing was connected (already closed or never connected); a \
     selected profile reconnects automatically on the next tool / no había nada conectado \
     (ya estaba cerrado o nunca se conectó); un perfil seleccionado reconecta solo en la \
     próxima tool";

/// Nota 0.3.1 cuando la detección (`access_lost`) dispara y llegó una key:
/// el re-enrol con la MISMA identidad consumió la key y restauró los
/// grupos. Los avisos no fatales del enrolamiento (p. ej. 3857) se añaden
/// a la nota aparte.
const NOTE_REENROLL: &str = "access lost after server reset → privilege key used to \
     re-enroll (same identity) / acceso perdido tras reset del servidor → privilege key \
     usada para re-enrolar (misma identidad)";

/// Nota 0.3.1 cuando la detección dispara SIN key: NO es error (se conecta
/// como guest), pero el aviso debe ser claro y accionable.
const NOTE_LOST_NO_KEY: &str = "bot lost its server groups on this server (server \
     reset/restart?): ask the user for a NEW single-use privilege key and call \
     server_connect again with it / el bot perdió sus grupos en este servidor \
     (¿reset/reinicio?): pide al usuario una privilege key nueva de un solo uso y \
     vuelve a llamar server_connect con ella";

// ---------------------------------------------------------------------------
// Argumentos (plano, estilo del repo; enums planos tolerantes como
// GroupKindArg: `rename_all = "lowercase"` + `Default`)
// ---------------------------------------------------------------------------

/// Modo de handshake del EDITOR (decisión D4; naming lowercase del modelo).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ClientModeArg {
    /// EN: try TeaSpeak first, fall back to TS3. ES: intenta TeaSpeak y cae
    /// a TS3.
    #[default]
    Auto,
    /// EN: force the TeaSpeak handshake. ES: fuerza el handshake TeaSpeak.
    Teaspeak,
    /// EN: force the classic TS3 handshake. ES: fuerza el handshake TS3
    /// clásico.
    Ts3,
}

impl From<ClientModeArg> for profiles::ClientMode {
    fn from(mode: ClientModeArg) -> Self {
        match mode {
            ClientModeArg::Auto => profiles::ClientMode::Auto,
            ClientModeArg::Teaspeak => profiles::ClientMode::Teaspeak,
            ClientModeArg::Ts3 => profiles::ClientMode::Ts3,
        }
    }
}

/// Argumentos de `server_connect`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ServerConnectArgs {
    /// EN: IP or hostname of the TeaSpeak server. ES: IP o hostname del
    /// servidor TeaSpeak.
    pub host: String,
    /// EN: port (default 9987). ES: puerto (por defecto 9987).
    #[serde(default)]
    pub port: Option<u16>,
    /// EN: single-use privilege key: for a NEW server (ask the user if
    /// needed; NEVER invent one; it is consumed on enroll and NEVER stored,
    /// logged or returned), or for a KNOWN server where the bot lost its
    /// groups after a server reset (re-enrolls the existing profile with
    /// the SAME identity). ES: privilege key de un solo uso: para un
    /// servidor NUEVO (pídesela al usuario si hace falta; JAMÁS la
    /// inventes; se consume al enrolar y NUNCA se guarda, loguea ni
    /// devuelve), o para un servidor CONOCIDO donde el bot perdió sus
    /// grupos tras un reset (re-enrola el perfil existente con la MISMA
    /// identidad).
    #[serde(default)]
    pub privilege_key: Option<String>,
    /// EN: profile name to create (default: auto `srv-<host>`; must be
    /// [A-Za-z0-9_-]). ES: nombre del perfil a crear (por defecto: auto
    /// `srv-<host>`; debe ser [A-Za-z0-9_-]).
    #[serde(default)]
    pub name: Option<String>,
    /// EN: nickname prefix (default "Bot Edicion"). ES: prefijo de nickname
    /// (por defecto "Bot Edicion").
    #[serde(default)]
    pub nickname_prefix: Option<String>,
    /// EN: client handshake mode (default auto). ES: modo de handshake del
    /// cliente (por defecto auto).
    #[serde(default)]
    pub client_mode: Option<ClientModeArg>,
}

// ---------------------------------------------------------------------------
// Salidas (Serialize + JsonSchema, planas)
// ---------------------------------------------------------------------------

/// Grupo de servidor otorgado por la key (fila de `granted_groups`).
#[derive(Debug, Serialize, JsonSchema)]
pub struct GrantedGroup {
    /// sgid del grupo otorgado.
    pub id: u32,
    /// Nombre EXACTO del grupo (DATO).
    pub name: String,
}

/// Sub-reporte del cierre del perfil previo (switch) — serializable.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SwitchShutdownReport {
    /// Perfil al que pertenecía el cierre (siempre 1: el perfil previo).
    pub profiles_connected: usize,
    /// Gestores de probes YA creados que se barrieron.
    pub managers_swept: usize,
    /// Huérfanas eliminadas por el barrido.
    pub orphans_swept: usize,
    /// Conexiones EDITOR desconectadas limpiamente.
    pub editors_disconnected: usize,
    /// True si el presupuesto del cierre se agotó (lo pendiente lo barre el
    /// próximo arranque).
    pub budget_exhausted: bool,
}

impl From<&crate::server::ShutdownReport> for SwitchShutdownReport {
    fn from(report: &crate::server::ShutdownReport) -> Self {
        Self {
            profiles_connected: report.profiles_connected,
            managers_swept: report.managers_swept,
            orphans_swept: report.orphans_swept,
            editors_disconnected: report.editors_disconnected,
            budget_exhausted: report.budget_exhausted,
        }
    }
}

/// Salida de `server_connect` (plana). La `privilege_key` NO tiene campo:
/// su valor jamás aparece aquí.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ServerConnectOutput {
    /// True si quedó conectado al terminar.
    pub connected: bool,
    /// True = ya estaba conectado a ese host:port (respuesta idempotente:
    /// no se re-enroló ni se reconectó).
    pub already: bool,
    /// Perfil usado o creado.
    pub profile: String,
    /// Host pedido (recortado).
    pub host: String,
    /// Puerto usado.
    pub port: u16,
    /// Modo de handshake usado ("auto" / "teaspeak" / "ts3").
    pub mode_used: String,
    /// Estado de la conexión ("Connected").
    pub state: String,
    /// Grupos protegidos G2 ACTIVOS en la conexión (perfil ∪ nombre
    /// "admin", hallazgo 4).
    pub protected_server_groups: Vec<u32>,
    /// Sólo enrol NUEVO: grupos otorgados por la key (id + nombre).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub granted_groups: Option<Vec<GrantedGroup>>,
    /// Sólo enrol NUEVO: avisos no fatales del enrolamiento.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
    /// Notas ("profile exists: key ignored/not consumed", fallo no fatal
    /// del switch, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Perfil previo si cambió de servidor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switched_from: Option<String>,
    /// Reporte del cierre del perfil previo (best-effort).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switch_report: Option<SwitchShutdownReport>,
}

/// Salida de `server_disconnect`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ServerDisconnectOutput {
    /// True si HABÍA conexión y se cerró (false = no había nada).
    pub disconnected: bool,
    /// Perfil al que pertenecía la conexión cerrada (None = no había).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Reporte del cierre (barrido de probes + desconexión limpia).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<SwitchShutdownReport>,
    /// La conexión quedó CERRADA y cualquier tool posterior RECONECTA sola
    /// (no hay que volver a llamar server_connect para el mismo servidor).
    pub note: String,
}

// ---------------------------------------------------------------------------
// Lógica PURA (testeable offline): nombre auto, decisión de camino, audit
// ---------------------------------------------------------------------------

/// Perfil conocido recortado a lo que la decisión y el re-enrol (0.3.1)
/// necesitan.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KnownProfile {
    /// Nombre del perfil.
    pub name: String,
    /// Host del récord.
    pub host: String,
    /// Puerto del récord.
    pub port: u16,
    /// Grupos protegidos G2 PERSISTIDOS del perfil (lo que la key otorgó
    /// en el enrol): entrada de [`access_lost`].
    pub protected: Vec<u32>,
    /// Prefijo de nickname DEL PERFIL (el re-enrol conserva el suyo).
    pub nickname_prefix: String,
    /// Modo de handshake DEL PERFIL (el re-enrol conserva el suyo).
    pub client_mode: profiles::ClientMode,
}

/// Camino que sigue `server_connect` (0.3.0, ola 2).
#[derive(Debug, Clone, PartialEq)]
enum ConnectPath {
    /// (1) Ya conectado a ese host:port: respuesta idempotente.
    Already {
        /// Nombre del perfil ya conectado.
        profile: String,
    },
    /// (2) Perfil conocido que casa host:port: reutilizar su identidad.
    Reuse {
        /// Nombre del perfil existente.
        profile: String,
        /// True si llegó una `privilege_key`: NO se consume (nota al output).
        key_ignored: bool,
    },
    /// (3) Servidor nuevo: enrolar con este nombre (key ya validada).
    Enroll {
        /// Nombre del perfil a crear (pedido o auto).
        name: String,
    },
}

/// Nombre de perfil automático: `srv-<host con '.' y ':' sustituidos por
/// '-'>` (el host es libre de caracteres; la validez la fija
/// `data::validate_profile_name`).
fn auto_profile_name(host: &str) -> String {
    format!("srv-{}", host.replace(['.', ':'], "-"))
}

/// Etiqueta lowercase del modo usado (salidas; el mismo naming del modelo
/// de perfiles que usa `EnrollOutcome`).
fn mode_label(mode: ConnClientMode) -> &'static str {
    match mode {
        ConnClientMode::Auto => "auto",
        ConnClientMode::Teaspeak => "teaspeak",
        ConnClientMode::Ts3 => "ts3",
    }
}

/// Detección de pérdida de acceso (0.3.1): TRUE sólo si el perfil enroló
/// con grupos protegidos (`protected_server_groups` persistido, lo que la
/// key otorgó en el enrol) y la intersección con los grupos ACTUALES del
/// bot en la conexión viva es vacía.
///
/// * Cubre el «sólo grupo default»: tras un reset el bot queda como guest
///   (el grupo default es implícito o distinto), así que la intersección
///   es vacía aunque `bot_groups` no esté vacío del todo.
/// * Un perfil SIN grupos protegidos = estado desconocido (import sin
///   admin, key sin grupos) → NO dispara (fail-safe, no fail-noisy).
fn access_lost(profile_protected: &[u32], bot_groups: &[u32]) -> bool {
    !profile_protected.is_empty()
        && bot_groups
            .iter()
            .all(|sgid| !profile_protected.contains(sgid))
}

/// El perfil conocido por nombre EXACTO (los caminos con detección lo
/// usan; en Already/Reuse el nombre existe por construcción del camino).
fn known_by_name<'a>(known: &'a [KnownProfile], name: &str) -> Option<&'a KnownProfile> {
    known.iter().find(|p| p.name == name)
}

/// Decisión PURA de `server_connect` (unit-testable offline; `decide_*` es
/// el mismo split cores/wrapper del resto de tools):
///
/// 1. conexión viva al MISMO host:port → `Already` (idempotencia primero,
///    aunque el `name` pedido no coincida);
/// 2. un perfil conocido casa host:port → `Reuse`; con `name` distinto →
///    error que sugiere el nombre existente;
/// 3. servidor nuevo → `Enroll` (sin key → error bilingüe accionable;
///    colisión del nombre con OTRO host:port → error que sugiere `name`
///    explícito).
fn decide_connect(
    host: &str,
    port: u16,
    requested_name: Option<&str>,
    connected_address: Option<&str>,
    connected_profile: Option<&str>,
    known: &[KnownProfile],
    privilege_key: Option<&str>,
) -> Result<ConnectPath, ToolError> {
    // (1) Idempotencia: misma dirección + conexión viva de verdad.
    let address = format!("{host}:{port}");
    if let (Some(addr), Some(profile)) = (connected_address, connected_profile)
        && addr == address
    {
        return Ok(ConnectPath::Already {
            profile: profile.to_owned(),
        });
    }

    // (2) Perfil conocido que casa host:port.
    if let Some(existing) = known.iter().find(|p| p.host == host && p.port == port) {
        if let Some(name) = requested_name
            && name != existing.name
        {
            return Err(ToolError::new(format!(
                "host {host}:{port} is already enrolled as profile '{}': pass \
                 name=\"{}\" or omit it (its identity is reused) / Spanish: el host \
                 {host}:{port} ya está enrolado como perfil '{}': pasa name=\"{}\" u \
                 omítelo (su identidad se reutiliza)",
                existing.name, existing.name, existing.name, existing.name
            )));
        }
        return Ok(ConnectPath::Reuse {
            profile: existing.name.clone(),
            key_ignored: privilege_key.is_some(),
        });
    }

    // (3) Servidor nuevo: nombre pedido o auto, validado como componente de
    // ruta; colisión con otro host:port → error con sugerencia explícita.
    let name = match requested_name {
        Some(raw) => {
            data::validate_profile_name(raw).map_err(|error| ToolError::new(error.to_string()))?
        }
        None => {
            let auto = auto_profile_name(host);
            data::validate_profile_name(&auto).map_err(|_| {
                ToolError::new(format!(
                    "the auto profile name '{auto}' is not a valid profile name \
                     ([A-Za-z0-9_-], 1..=64): pass an explicit `name` / Spanish: el \
                     nombre de perfil automático '{auto}' no es válido \
                     ([A-Za-z0-9_-], 1..=64): pasa un `name` explícito"
                ))
            })?
        }
    };
    if let Some(other) = known.iter().find(|p| p.name == name) {
        return Err(ToolError::new(format!(
            "profile name '{name}' is already taken by {other_host}:{other_port}: pass an \
             explicit `name` / Spanish: el nombre de perfil '{name}' ya lo usa \
             {other_host}:{other_port}: pasa un `name` explícito",
            other_host = other.host,
            other_port = other.port
        )));
    }
    if privilege_key.is_none() {
        return Err(ToolError::new(format!(
            "server {host}:{port} is NOT enrolled: a single-use privilege key is required \
             (ask the user; the owner generates it with token_create on another admin / \
             serveradmin; it is consumed on enroll and NEVER stored). Do NOT invent a \
             key. / Spanish: el servidor {host}:{port} NO está enrolado: hace falta una \
             privilege key de un solo uso (pídesela al usuario; el dueño la genera con \
             token_create desde otro admin / serveradmin; se consume al enrolar y jamás \
             se guarda). NO inventes una key."
        )));
    }
    Ok(ConnectPath::Enroll { name })
}

/// Host SIN espacios (trim) y no vacío.
fn clean_host(raw: &str) -> Result<String, ToolError> {
    let host = raw.trim();
    if host.is_empty() {
        return Err(ToolError::new(
            "host cannot be empty / Spanish: host no puede quedar vacío".to_owned(),
        ));
    }
    Ok(host.to_owned())
}

/// Une las notas del output (`None` si no hay ninguna).
fn join_notes(notes: Vec<String>) -> Option<String> {
    (!notes.is_empty()).then(|| notes.join("; "))
}

/// Ejecuta [`enroll_core`] en un HILO dedicado con su PROPIO runtime
/// current-thread y devuelve el resultado por un oneshot. La firma replica
/// la del core (el mismo contrato de la ola 1); el allow de
/// `too_many_arguments` es el mismo que usa el core.
///
/// ¿Por qué el rodeo? El future de `enroll_core` NO es `Send` (su parámetro
/// `progress: Option<&dyn Fn(&str)>` vive entre awaits DENTRO del core y
/// `&dyn Fn` no es `Send`; `enroll.rs` está fuera del alcance de esta
/// tarea), mientras que el macro `#[tool]` exige futures `+ Send` para el
/// router. El future del enrolamiento se construye y se polla ENTERO dentro
/// del hilo (single-thread), así que nunca cruza hilos. El enrolamiento es
/// una operación rara (una por servidor): el costo del hilo es irrelevante.
/// La key entra como `String` dueño y SOLO se presta dentro del hilo —
/// jamás sale de él (D7).
#[allow(clippy::too_many_arguments)]
async fn enroll_core_detached(
    dir: std::path::PathBuf,
    profile_name: String,
    host: String,
    port: u16,
    identity: bed_conn::identity::Identity,
    privilege_key: Option<String>,
    nickname_prefix: String,
    client_mode: profiles::ClientMode,
) -> Result<EnrollOutcome, CliError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("bot-edicion-enroll".to_owned())
        .spawn(move || {
            let result = (|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| {
                        CliError::Message(format!("runtime del enrolamiento: {error}"))
                    })?;
                runtime.block_on(enroll_core(
                    &dir,
                    &profile_name,
                    &host,
                    port,
                    &identity,
                    privilege_key.as_deref(),
                    &nickname_prefix,
                    client_mode,
                    None, // silencioso: los avisos van en EnrollOutcome.warnings
                ))
            })();
            let _ = tx.send(result);
        })
        .map_err(|error| CliError::Message(format!("hilo del enrolamiento: {error}")))?;
    // Si el hilo murió de golpe (panic), el sender cae sin enviar: error
    // claro en vez de un silencio eterno.
    rx.await.map_err(|_| {
        CliError::Message("el enrolamiento murió sin resultado (hilo perdido)".to_owned())
    })?
}

/// Re-enrola el perfil EXISTENTE con su MISMA identidad y la key NUEVA
/// (0.3.1): el bot perdió sus grupos en un servidor conocido (reset/
/// reinicio) y la key llegó — se consume en vez de ignorarla.
///
/// * [`ProfileManager::disconnect_current`] best-effort ANTES (los errores
///   van al log y NO derriban el re-enrol).
/// * [`enroll_core`] (vía [`enroll_core_detached`], hilo dedicado) es la
///   ÚNICA fuente que escribe el perfil: consume la key con
///   `privilegekeyuse`, recalcula los otorgados y persiste bajo el cerrojo
///   — con el nombre/prefijo/modo DEL PERFIL persistido (semántica Reuse).
/// * Después sincroniza el mapa vivo ([`ProfileManager::reload_profiles`]),
///   re-selecciona el perfil y reconecta ([`ProfileManager::current_connected`])
///   para recalcular G2/G3 con los grupos nuevos.
///
/// La key entra por `&str` y SOLO se presta al hilo del enrolamiento:
/// jamás va a notas, errores, output ni auditoría (D7).
async fn reenroll_profile(
    ctx: &ToolCtx,
    record: &KnownProfile,
    key: &str,
    notes: &mut Vec<String>,
) -> Result<Arc<ConnectedProfile>, ToolError> {
    // 1. Cierre best-effort de la conexión actual (guest sin grupos): un
    // fallo aquí queda en el log y NO aborta el re-enrol.
    if let Err(error) = ctx.profiles.disconnect_current("re-enroll (0.3.1)").await {
        tracing::warn!(
            profile = %record.name,
            error = %error,
            "el cierre previo al re-enrol falló (no fatal)"
        );
    }
    // 2. Identidad EXISTENTE del perfil (loader COMPARTIDO con
    // `connect_profile` en server.rs: lo que se perdió con el reset son los
    // GRUPOS, no la identidad — misma uid ⇒ mismo cldbid ⇒ la key otorga al
    // cliente que ya está en la base del server).
    let identity = data::load_profile_identity(ctx.profiles.data_dir(), &record.name)
        .map_err(ToolError::from)?;
    // 3. Re-enrol con MISMA identidad y MISMO nombre (el core consume la
    // key; silencioso: los avisos no fatales llegan en `EnrollOutcome`).
    let outcome = enroll_core_detached(
        ctx.profiles.data_dir().to_owned(),
        record.name.clone(),
        record.host.clone(),
        record.port,
        identity,
        Some(key.to_owned()),
        record.nickname_prefix.clone(),
        record.client_mode,
    )
    .await
    .map_err(|error| {
        ToolError::new(format!(
            "re-enroll failed ({error}); you can call server_connect again WITHOUT the \
             privilege key to reconnect as guest / Spanish: el re-enrol falló ({error}); \
             puedes volver a llamar server_connect SIN privilege key para reconectar \
             como guest"
        ))
    })?;
    // 4. Sincronizar el mapa vivo con lo persistido y recalcular G2/G3.
    ctx.profiles.reload_profiles()?;
    ctx.profiles.set_current(Some(record.name.clone()));
    // Si la reconexión con guard falla AUNQUE el re-enrol ya consumió la
    // key y restauró los grupos, el error NO puede parecer un fallo del
    // re-enrol: el perfil queda seleccionado y CUALQUIER tool reintenta la
    // conexión sola (no pedir otra key).
    let state = ctx.profiles.current_connected().await.map_err(|error| {
        ToolError::new(format!(
            "re-enroll OK (key consumed, groups restored) but reconnect failed: \
             {error}; the profile is selected and ANY tool retries the connection \
             automatically — do NOT ask for another key / Spanish: re-enrol OK \
             (key consumida, grupos restaurados) pero la reconexión falló: \
             {error}; el perfil queda seleccionado y cualquier tool reintenta la \
             conexión sola — NO pidas otra key"
        ))
    })?;
    // 5. Notas: la key se usó para re-enrolar + avisos no fatales (p. ej.
    // el 3857 «ya usada») del EnrollOutcome.
    notes.push(NOTE_REENROLL.to_owned());
    let warnings: Vec<String> = outcome
        .warnings
        .iter()
        .map(|warning| warning.trim().to_owned())
        .collect();
    if !warnings.is_empty() {
        notes.push(warnings.join("; "));
    }
    Ok(state)
}

/// Arguments del evento de auditoría de `server_connect`: SOLO
/// host/port/profile y `name` SI EL USARIO LO PIDIÓ. La `privilege_key`
/// JAMÁS aparece (ni siquiera vacía) — es un secreto de un solo uso (D7).
fn connect_audit_arguments(
    host: &str,
    port: u16,
    profile: &str,
    requested_name: Option<&str>,
) -> Value {
    let mut args = json!({ "host": host, "port": port, "profile": profile });
    if let Some(name) = requested_name {
        args["name"] = json!(name);
    }
    args
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

#[tool_router(router = conn_tools, vis = "pub(crate)", allow_empty)]
impl BotServer {
    /// EN: Connect the bot to a TeaSpeak server. KNOWN server (a profile with
    /// the same host:port already exists): its enrolled identity is REUSED and
    /// `privilege_key` is IGNORED (not consumed). KNOWN server where the bot
    /// LOST its groups (server reset/restart): pass a NEW privilege key to
    /// re-enroll the existing profile with the SAME identity; without a key
    /// you connect as guest and get a warning. NEW server: a single-use
    /// `privilege_key` is REQUIRED — ask the user for it (the owner generates
    /// it with token_create on another admin / serveradmin; it is consumed on
    /// enroll and NEVER stored or logged); never invent one. If ANOTHER
    /// server is connected, it is disconnected first (switch; best-effort).
    /// Spanish: conecta el bot a un servidor TeaSpeak. Servidor CONOCIDO (ya
    /// existe un perfil con ese host:port): se REUTILIZA su identidad
    /// enrolada y `privilege_key` se IGNORA (no se consume). Servidor
    /// CONOCIDO donde el bot PERDIÓ sus grupos (reset/reinicio): pasa una
    /// privilege key NUEVA para re-enrolar el perfil existente con la MISMA
    /// identidad; sin key conectas como guest y recibes un aviso. Servidor
    /// NUEVO: EXIGE una `privilege_key` de un solo uso — pídesela al usuario
    /// (el dueño la genera con token_create desde otro admin / serveradmin;
    /// se consume al enrolar y JAMÁS se guarda ni se loguea); nunca la
    /// inventes. Si había OTRO servidor conectado, se desconecta antes
    /// (switch; best-effort).
    /// Ejemplo / Example: {"host":"203.0.113.10","port":5050}
    #[tool(name = "server_connect")]
    async fn server_connect(
        &self,
        Parameters(args): Parameters<ServerConnectArgs>,
    ) -> Result<Json<ServerConnectOutput>, ToolError> {
        let ctx: ToolCtx = self.tool_ctx();
        let host = clean_host(&args.host)?;
        let port = args.port.unwrap_or(DEFAULT_PORT);
        // La key se recorta (como la CLI) y SOLO se usa como préstamo en el
        // enrolamiento: jamás se copia a notas, audit, errores ni output.
        let key = args
            .privilege_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty());

        // Peek SIN conectar (D8): la conexión viva del perfil actual, si la hay.
        let current = ctx.profiles.current_if_connected();
        let connected = current.as_ref().map(|state| {
            (
                state.probe_params().address.clone(),
                state.name().to_owned(),
            )
        });
        let known: Vec<KnownProfile> = ctx
            .profiles
            .known_profiles()
            .into_iter()
            .map(|(name, profile)| KnownProfile {
                name,
                host: profile.host,
                port: profile.port,
                protected: profile.protected_server_groups,
                nickname_prefix: profile.nickname_prefix,
                client_mode: profile.client_mode,
            })
            .collect();

        match decide_connect(
            &host,
            port,
            args.name.as_deref(),
            connected.as_ref().map(|(addr, _)| addr.as_str()),
            connected.as_ref().map(|(_, name)| name.as_str()),
            &known,
            key,
        )? {
            ConnectPath::Already { profile } => {
                let mut state = current.expect("Already sólo se decide con conexión viva");
                let mut notes: Vec<String> = Vec::new();
                let mut already = true;
                // Detección 0.3.1 sobre la conexión EXISTENTE: los grupos
                // del guard se resolvieron AL CONECTAR — un server reset
                // tumba la conexión y el reintento entra como guest, así
                // que la conexión viva de un reset trae los grupos vacíos.
                let record = known_by_name(&known, &profile).cloned();
                let lost = record
                    .as_ref()
                    .map(|r| access_lost(&r.protected, &state.guard().editor_groups))
                    .unwrap_or(false);
                if lost {
                    match key {
                        // Re-enrol con la MISMA identidad: la conexión viva
                        // (guest) se sustituye por una con los grupos; el
                        // output deja de ser idempotente porque SÍ hubo
                        // trabajo (`already:false`).
                        Some(key) => {
                            let record =
                                record.expect("el perfil existe en `known` (camino Already)");
                            state = reenroll_profile(&ctx, &record, key, &mut notes).await?;
                            already = false;
                        }
                        // Sin key: se queda conectado como guest con aviso
                        // accionable (NO es error).
                        None => notes.push(NOTE_LOST_NO_KEY.to_owned()),
                    }
                }
                let mut out = connected_base(&state, &profile, &host, port);
                out.already = already;
                out.note = join_notes(notes);
                finish_connect_audit(&ctx, &state, &host, port, &profile, args.name.as_deref())?;
                Ok(Json(out))
            }
            ConnectPath::Reuse {
                profile,
                key_ignored,
            } => {
                // MAJOR 3 (review 0.3.0): si llegó un `nickname_prefix`
                // (aquí se ignora: el perfil conserva el suyo), se valida
                // IGUAL antes de tocar nada — fallar rápido con un valor
                // inválido, sin red y sin cerrar la conexión previa.
                if let Some(prefix) = args.nickname_prefix.as_deref() {
                    validate_nickname_prefix(prefix)
                        .map_err(|error| ToolError::new(error.to_string()))?;
                }
                // Switch primero (el cierre usa `current`): si hay conexión
                // viva de OTRO host, se desconecta ANTES de conectar este.
                let (switched_from, switch_report, mut notes) =
                    switch_away(&ctx, current.as_ref()).await;
                ctx.profiles.set_current(Some(profile.clone()));
                let record = known_by_name(&known, &profile).cloned();
                // Detección 0.3.1 (aquí vive el bug real) + conexión. DOS
                // formas de perder el acceso tras un reset/reinicio:
                //
                // a) la conexión se prepara pero el bot entró como GUEST
                //    (grupos vivos sin cruce con los protegidos);
                // b) la conexión con guard NI SIQUIERA se prepara: el Guest
                //    del server no tiene el `servergrouplist` que la unión
                //    G2 (hallazgo 4) exige en `connect_profile` → 2568.
                //    (Observado en el fixture y en el server real: es EL
                //    síntoma del reset.) El core de enrol trabaja a nivel
                //    guest y NO necesita el guard, así que el re-enrol
                //    procede igual.
                let state = match ctx.profiles.current_connected().await {
                    Ok(state) => {
                        let lost = record
                            .as_ref()
                            .map(|r| access_lost(&r.protected, &state.guard().editor_groups))
                            .unwrap_or(false);
                        if lost {
                            match key {
                                // Key llegó: RE-ENROLAR (no ignorar) con la
                                // MISMA identidad y el nombre del perfil.
                                Some(key) => {
                                    let record =
                                        record.expect("el perfil existe en `known` (camino Reuse)");
                                    reenroll_profile(&ctx, &record, key, &mut notes).await?
                                }
                                // Sin key: guest con aviso accionable (NO
                                // es error).
                                None => {
                                    notes.push(NOTE_LOST_NO_KEY.to_owned());
                                    state
                                }
                            }
                        } else {
                            if key_ignored {
                                notes.push(
                                    "profile exists: privilege key ignored (not consumed) / \
                                     ya existe el perfil: privilege key ignorada (no consumida)"
                                        .to_owned(),
                                );
                            }
                            state
                        }
                    }
                    Err(error) => {
                        // Sin grupos protegidos persistidos (estado
                        // desconocido) el error es tal cual; con ellos, lo
                        // más probable es la pérdida de acceso.
                        let record = match record {
                            Some(r) if !r.protected.is_empty() => r,
                            _ => return Err(ToolError::from(error)),
                        };
                        match key {
                            Some(key) => {
                                notes.push(format!(
                                    "guarded connect failed before detection ({error}); \
                                     treating it as lost access / la conexión con guard falló \
                                     antes de la detección ({error}); se trata como pérdida \
                                     de acceso"
                                ));
                                reenroll_profile(&ctx, &record, key, &mut notes).await?
                            }
                            None => {
                                return Err(ToolError::new(format!(
                                    "{error}. Most likely the bot lost its groups (server \
                                     reset): ask the user for a NEW single-use privilege key \
                                     and call server_connect again with it / Spanish: {error}. \
                                     Lo más probable es que el bot perdiera sus grupos (reset \
                                     del servidor): pide al usuario una privilege key nueva de \
                                     un solo uso y vuelve a llamar server_connect con ella"
                                )));
                            }
                        }
                    }
                };
                let mut out = connected_base(&state, &profile, &host, port);
                out.note = join_notes(notes);
                out.switched_from = switched_from;
                out.switch_report = switch_report;
                finish_connect_audit(&ctx, &state, &host, port, &profile, args.name.as_deref())?;
                Ok(Json(out))
            }
            ConnectPath::Enroll { name } => {
                let prefix = args
                    .nickname_prefix
                    .clone()
                    .unwrap_or_else(|| data::DEFAULT_NICKNAME_PREFIX.to_owned());
                // MAJOR 3 (review 0.3.0): validar el nickname ANTES de
                // enrolar y antes del switch (mismo criterio y mensaje que
                // la CLI, sin tocar la red): un prefijo vacío o con nickname
                // > 30 caracteres sería rechazado por el server en el cable
                // (1538) DESPUÉS de consumir la key y de cerrar la conexión
                // previa.
                validate_nickname_prefix(&prefix)
                    .map_err(|error| ToolError::new(error.to_string()))?;
                let (switched_from, switch_report, notes) =
                    switch_away(&ctx, current.as_ref()).await;
                let mode = args
                    .client_mode
                    .map(profiles::ClientMode::from)
                    .unwrap_or_default();
                // Identidad FRESCA: el enrolamiento es de un solo uso por
                // diseño (la identidad nueva es la que recibe los grupos).
                let identity = bed_conn::identity::create();
                // Silencioso (progress: None): el progreso va al log, no al
                // cable; los avisos no fatales llegan en `EnrollOutcome`.
                // (El core corre en un hilo dedicado: ver
                // `enroll_core_detached` — su future no es Send.)
                let outcome = enroll_core_detached(
                    ctx.profiles.data_dir().to_owned(),
                    name.clone(),
                    host.clone(),
                    port,
                    identity,
                    key.map(str::to_owned),
                    prefix,
                    mode,
                )
                .await?;
                // MINOR 3 (review 0.3.0): `enroll_core` — bajo el cerrojo de
                // persistencia de perfiles (MAJOR 2) — es la ÚNICA fuente que
                // escribe el perfil (con SUS defaults, no otros propios);
                // aquí sólo se sincroniza el mapa vivo con lo persistido.
                ctx.profiles.reload_profiles()?;
                ctx.profiles.set_current(Some(name.clone()));
                let state = ctx.profiles.current_connected().await?;
                let mut out = connected_base(&state, &name, &host, port);
                out.granted_groups = Some(
                    outcome
                        .granted
                        .iter()
                        .map(|(id, group)| GrantedGroup {
                            id: *id,
                            name: group.clone(),
                        })
                        .collect(),
                );
                out.warnings = (!outcome.warnings.is_empty()).then(|| outcome.warnings.clone());
                out.note = join_notes(notes);
                out.switched_from = switched_from;
                out.switch_report = switch_report;
                finish_connect_audit(&ctx, &state, &host, port, &name, args.name.as_deref())?;
                Ok(Json(out))
            }
        }
    }

    /// English: close the bot's connection to the server (the bot LEAVES the
    /// TS3 server); call it when the work is DONE; after 60 s idle the bot
    /// also disconnects by itself. Spanish: cierra la conexión del bot con el
    /// servidor (el bot SE SALE del TS3); llámala al TERMINAR el trabajo;
    /// tras 60 s sin uso también se desconecta solo.
    #[tool(name = "server_disconnect")]
    async fn server_disconnect(&self) -> Result<Json<ServerDisconnectOutput>, ToolError> {
        let ctx: ToolCtx = self.tool_ctx();
        let reason = format!("server_disconnect (session {})", ctx.session_id());
        // El ConnectedProfile se toma ANTES del cierre (la auditoría necesita
        // su audit log; el cierre real lo hace disconnect_current sobre su
        // propia celda).
        let peek = ctx.profiles.current_if_connected();
        let profile = peek.as_ref().map(|state| state.name().to_owned());
        let outcome = ctx.profiles.disconnect_current(&reason).await;
        match outcome {
            Ok(report) => {
                // Auditoría (siempre que haya perfil actual): con conexión el
                // evento sale por el audit log del perfil; sin ella se abre
                // el `audit.jsonl` del perfil actual para el {connected:false}.
                if let Some(state) = &peek {
                    audit_event(
                        state,
                        ctx.session_id(),
                        "server_disconnect",
                        json!({ "connected": true, "profile": profile }),
                        AuditOutcome::Ok,
                    )?;
                } else {
                    audit_disconnect_without_connection(&ctx.profiles, ctx.session_id())?;
                }
                let disconnected = report.is_some();
                Ok(Json(ServerDisconnectOutput {
                    disconnected,
                    profile,
                    report: report.as_ref().map(SwitchShutdownReport::from),
                    note: if disconnected {
                        NOTE_DISCONNECTED.to_owned()
                    } else {
                        NOTE_NOTHING.to_owned()
                    },
                }))
            }
            Err(error) => {
                // Camino teórico (hoy disconnect_current nunca devuelve Err):
                // se audita como Err con el peek y se propaga como ToolError.
                if let Some(state) = &peek {
                    audit_event(
                        state,
                        ctx.session_id(),
                        "server_disconnect",
                        json!({ "connected": true, "profile": profile }),
                        AuditOutcome::Err {
                            code: "disconnect_failed".to_owned(),
                            message: error.to_string(),
                        },
                    )?;
                }
                Err(ToolError::from(error))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers de los wrappers (fuera del bloque #[tool_router] para que la
// macro no los toque)
// ---------------------------------------------------------------------------

/// Base de la salida cuando quedó conectado (los campos del camino —
/// granted/warnings/notas/switch — los rellena cada rama).
fn connected_base(
    state: &ConnectedProfile,
    profile: &str,
    host: &str,
    port: u16,
) -> ServerConnectOutput {
    ServerConnectOutput {
        connected: true,
        already: false,
        profile: profile.to_owned(),
        host: host.to_owned(),
        port,
        mode_used: mode_label(state.mode_used()).to_owned(),
        state: format!("{:?}", state.connection().state()),
        protected_server_groups: state.guard().protected_server_groups.clone(),
        granted_groups: None,
        warnings: None,
        note: None,
        switched_from: None,
        switch_report: None,
    }
}

/// Desconecta la conexión viva previa (paso 4 del algoritmo: switch
/// best-effort ANTES de conectar la nueva). Devuelve (perfil previo,
/// reporte del cierre, notas si el cierre falló — NO es fatal).
async fn switch_away(
    ctx: &ToolCtx,
    current: Option<&Arc<ConnectedProfile>>,
) -> (Option<String>, Option<SwitchShutdownReport>, Vec<String>) {
    let Some(state) = current else {
        return (None, None, Vec::new());
    };
    let from = state.name().to_owned();
    let mut notes = Vec::new();
    let report = match ctx.profiles.disconnect_current("switch").await {
        Ok(report) => report.map(|report| SwitchShutdownReport::from(&report)),
        Err(error) => {
            notes.push(format!("{SWITCH_FAILED_NOTE}: {error}"));
            None
        }
    };
    (Some(from), report, notes)
}

/// Auditoría de `server_connect` AL FINAL (con conexión): el audit log
/// pertenece al `ConnectedProfile` resultante. Si el enrolamiento falló
/// ANTES de conectar no hay dónde escribir el evento (el error ya llegó a
/// la IA como ToolError) — así se documenta, no se inventa un log.
/// Los arguments llevan SOLO host/port/profile/name: la `privilege_key`
/// JAMÁS (ni siquiera como campo vacío) — ver [`connect_audit_arguments`].
fn finish_connect_audit(
    ctx: &ToolCtx,
    state: &ConnectedProfile,
    host: &str,
    port: u16,
    profile: &str,
    requested_name: Option<&str>,
) -> Result<(), ToolError> {
    audit_event(
        state,
        ctx.session_id(),
        "server_connect",
        connect_audit_arguments(host, port, profile, requested_name),
        AuditOutcome::Ok,
    )
}

/// Auditoría de `server_disconnect` SIN conexión: el evento
/// `{connected:false}` (outcome Ok) se escribe en el `audit.jsonl` del
/// perfil ACTUAL abriéndolo directamente (sin `ConnectedProfile` no hay
/// handle vivo). Sin perfil actual no hay dónde escribirlo: no existe
/// evento (documentado en el módulo).
fn audit_disconnect_without_connection(
    manager: &ProfileManager,
    session_id: &str,
) -> Result<(), ToolError> {
    let Some(name) = manager.current() else {
        return Ok(());
    };
    let event = AuditEvent {
        timestamp: now_unix(),
        profile: name.clone(),
        session_id: session_id.to_owned(),
        tool: "server_disconnect".to_owned(),
        arguments: json!({ "connected": false }),
        commands: Vec::new(), // las tools usan ServerApi; sin comandos crudos
        outcome: AuditOutcome::Ok,
        plan_id: None, // sin tokens no hay plan que referenciar (3.5 retirado)
    };
    let path = data::audit_file(manager.data_dir(), &name);
    let log = AuditLog::open(&path).map_err(ToolError::from)?;
    log.log(&event).map_err(ToolError::from)
}

// ---------------------------------------------------------------------------
// Tests offline: lógica PURA + tools SIN red (la red real es cobertura live)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use bed_conn::connection::ConnState;

    use super::*;

    /// Directorio temporal único, borrado al soltarlo (mismo patrón que
    /// `data.rs`/`lifecycle_offline.rs`).
    struct TempDir(PathBuf);

    impl TempDir {
        fn nuevo(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("el reloj del sistema avanza")
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "bot-edicion-tools-conn-{tag}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("crear directorio temporal");
            Self(dir)
        }

        fn ruta(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Perfil conocido rápido para las decisiones.
    fn known(name: &str, host: &str, port: u16) -> KnownProfile {
        KnownProfile {
            name: name.to_owned(),
            host: host.to_owned(),
            port,
            protected: Vec::new(),
            nickname_prefix: data::DEFAULT_NICKNAME_PREFIX.to_owned(),
            client_mode: profiles::ClientMode::default(),
        }
    }

    // ---- access_lost (0.3.1): pérdida de rango tras reset del server ----

    /// Conserva el acceso: la intersección NO es vacía → NO dispara.
    #[test]
    fn access_lost_conserva_el_acceso_no_dispara() {
        assert!(!access_lost(&[9], &[9]));
        assert!(!access_lost(&[9, 12], &[8, 12, 33]));
        assert!(!access_lost(&[9], &[8, 9]));
    }

    /// Perdió el rango (tras el reset sólo queda el grupo default o nada):
    /// dispara aunque `bot_groups` traiga algún grupo no protegido.
    #[test]
    fn access_lost_perdido_solo_default_dispara() {
        assert!(access_lost(&[9], &[]));
        assert!(access_lost(&[9], &[8]));
        assert!(access_lost(&[9, 12], &[8]));
    }

    /// Perfil SIN grupos protegidos persistidos = estado desconocido → NO
    /// dispara (fail-safe), haya grupos vivos o no.
    #[test]
    fn access_lost_perfil_sin_protegidos_no_dispara() {
        assert!(!access_lost(&[], &[]));
        assert!(!access_lost(&[], &[8]));
        assert!(!access_lost(&[], &[9]));
    }

    // ---- auto_profile_name ----

    /// El nombre auto sustituye '.' y ':' por '-' y pasa la validación de
    /// nombres (hosts normales).
    #[test]
    fn auto_profile_name_sustituye_puntos_y_dos_puntos() {
        assert_eq!(auto_profile_name("203.0.113.10"), "srv-203-0-113-10");
        assert_eq!(auto_profile_name("teaspeak"), "srv-teaspeak");
        assert_eq!(auto_profile_name("::1"), "srv---1");
        for host in ["203.0.113.10", "teaspeak"] {
            let name = auto_profile_name(host);
            data::validate_profile_name(&name)
                .unwrap_or_else(|e| panic!("el auto '{name}' debe ser válido: {e}"));
        }
    }

    // ---- decide_connect: los tres caminos y los errores ----

    /// (1) Ya conectado al mismo host:port → idempotente, aunque el `name`
    /// pedido no coincida y aunque sobre una key.
    #[test]
    fn decide_ya_conectado_mismo_host_es_idempotente() {
        let known = [known("local", "teaspeak", 9987)];
        let path = decide_connect(
            "teaspeak",
            9987,
            Some("otro"),
            Some("teaspeak:9987"),
            Some("local"),
            &known,
            Some("KEY"),
        )
        .expect("idempotente");
        assert_eq!(
            path,
            ConnectPath::Already {
                profile: "local".to_owned()
            }
        );
    }

    /// Distinta dirección conectada (o nada conectado) NO es idempotente.
    #[test]
    fn decide_otra_direccion_conectada_no_es_already() {
        let known = [known("local", "teaspeak", 9987)];
        // Conectado a otro host: cae al camino (2)/(3).
        let path = decide_connect(
            "203.0.113.10",
            5050,
            None,
            Some("teaspeak:9987"),
            Some("local"),
            &known,
            None,
        )
        .expect_err("nuevo servidor sin key: error");
        assert!(path.message().contains("privilege key"));
        assert!(path.message().contains("Spanish"), "bilingüe");
    }

    /// (2) Perfil conocido casa host:port → Reuse; con key, se reporta
    /// ignorada (NO se consume); con `name` distinto, error que sugiere el
    /// nombre existente.
    #[test]
    fn decide_reutiliza_perfil_conocido_y_los_nombres_casan() {
        let known = [known("local", "teaspeak", 9987)];

        let path = decide_connect("teaspeak", 9987, None, None, None, &known, None).expect("reuse");
        assert_eq!(
            path,
            ConnectPath::Reuse {
                profile: "local".to_owned(),
                key_ignored: false
            }
        );

        // Key presente en el camino (2): se ignora (no se consume).
        let path = decide_connect(
            "teaspeak",
            9987,
            None,
            None,
            None,
            &known,
            Some("KEY-QUE-NO-SE-CONSUME"),
        )
        .expect("reuse con key ignorada");
        assert_eq!(
            path,
            ConnectPath::Reuse {
                profile: "local".to_owned(),
                key_ignored: true
            }
        );

        // `name` igual al existente: también reuse.
        let path = decide_connect("teaspeak", 9987, Some("local"), None, None, &known, None)
            .expect("reuse con name correcto");
        assert_eq!(
            path,
            ConnectPath::Reuse {
                profile: "local".to_owned(),
                key_ignored: false
            }
        );

        // `name` distinto para un host ya enrolado: error que SUGIERE el nombre.
        let err = decide_connect("teaspeak", 9987, Some("otro"), None, None, &known, None)
            .expect_err("name distinto");
        let msg = err.message();
        assert!(msg.contains("local"), "sugiere el nombre existente: {msg}");
        assert!(msg.contains("Spanish"), "bilingüe: {msg}");
    }

    /// (3) Servidor nuevo: sin key → error bilingüe accionable; con key →
    /// Enroll con el nombre pedido o el auto; colisión de nombre con otro
    /// host:port → error que sugiere `name` explícito.
    #[test]
    fn decide_servidor_nuevo_exige_key_y_resuelve_nombres() {
        let known = [known("local", "teaspeak", 9987)];

        // Sin key: error claro que explica el enrolamiento.
        let err = decide_connect("203.0.113.10", 5050, None, None, None, &known, None)
            .expect_err("sin key");
        let msg = err.message();
        assert!(msg.contains("privilege key"), "mensaje: {msg}");
        assert!(msg.contains("token_create"), "accionable: {msg}");
        assert!(msg.contains("Spanish"), "bilingüe: {msg}");

        // Con key y sin `name`: auto "srv-<host>".
        let path = decide_connect("203.0.113.10", 5050, None, None, None, &known, Some("KEY"))
            .expect("enroll con auto");
        assert_eq!(
            path,
            ConnectPath::Enroll {
                name: "srv-203-0-113-10".to_owned()
            }
        );

        // Con key y `name` pedido: se usa tal cual (validado).
        let path = decide_connect(
            "203.0.113.10",
            5050,
            Some("produccion"),
            None,
            None,
            &known,
            Some("KEY"),
        )
        .expect("enroll con name");
        assert_eq!(
            path,
            ConnectPath::Enroll {
                name: "produccion".to_owned()
            }
        );

        // Colisión: el nombre pedido ya existe para OTRO host:port.
        let err = decide_connect(
            "203.0.113.10",
            5050,
            Some("local"),
            None,
            None,
            &known,
            Some("KEY"),
        )
        .expect_err("colisión de nombre");
        let msg = err.message();
        assert!(msg.contains("teaspeak:9987"), "cita al otro host: {msg}");
        assert!(msg.contains("Spanish"), "bilingüe: {msg}");

        // Auto nombre inválido (host con caracteres prohibidos): sugiere
        // `name` explícito.
        let err = decide_connect(
            "host_inválido.com",
            9987,
            None,
            None,
            None,
            &known,
            Some("KEY"),
        )
        .expect_err("auto inválido");
        assert!(
            err.message().contains("`name`"),
            "sugiere name explícito: {}",
            err.message()
        );

        // `name` pedido inválido: el error es el del validador.
        let err = decide_connect("h", 1, Some("no/valido"), None, None, &known, Some("KEY"))
            .expect_err("name inválido");
        assert!(
            err.message().contains("no/valido"),
            "el validador nombra el valor: {}",
            err.message()
        );
    }

    // ---- arguments de auditoría (canario contra la key) ----

    /// Los arguments del audit llevan SOLO host/port/profile (+ name si lo
    /// pidió el usuario): la key JAMÁS aparece ni como campo vacío.
    #[test]
    fn arguments_de_auditoria_nunca_llevan_la_key() {
        const KEY_CANARIA: &str = "KEY-CANARIA-de-prueba-4f3a";

        let args = connect_audit_arguments("203.0.113.10", 5050, "srv-x", Some("srv-x"));
        let text = args.to_string();
        assert!(!text.contains(KEY_CANARIA), "sin rastro de la key: {text}");
        assert!(!text.contains("privilege_key"), "ni el nombre: {text}");
        assert_eq!(
            args,
            serde_json::json!({
                "host": "203.0.113.10",
                "port": 5050,
                "profile": "srv-x",
                "name": "srv-x"
            })
        );

        // Sin `name` pedido: no existe la clave.
        let sin = connect_audit_arguments("h", 9987, "p", None);
        assert!(sin.get("name").is_none(), "{sin}");
    }

    // ---- etiquetas y conversiones ----

    #[test]
    fn mode_label_en_minusculas() {
        assert_eq!(mode_label(ConnClientMode::Auto), "auto");
        assert_eq!(mode_label(ConnClientMode::Teaspeak), "teaspeak");
        assert_eq!(mode_label(ConnClientMode::Ts3), "ts3");
    }

    #[test]
    fn client_mode_arg_mapea_al_modelo_de_perfiles() {
        assert_eq!(
            profiles::ClientMode::from(ClientModeArg::Auto),
            profiles::ClientMode::Auto
        );
        assert_eq!(
            profiles::ClientMode::from(ClientModeArg::Teaspeak),
            profiles::ClientMode::Teaspeak
        );
        assert_eq!(
            profiles::ClientMode::from(ClientModeArg::Ts3),
            profiles::ClientMode::Ts3
        );
        // Default: auto.
        assert_eq!(ClientModeArg::default(), ClientModeArg::Auto);
    }

    #[test]
    fn clean_host_recorta_y_rechaza_vacio() {
        assert_eq!(clean_host(" 203.0.113.10 ").unwrap(), "203.0.113.10");
        let err = clean_host("   ").expect_err("vacío");
        assert!(err.message().contains("empty"), "{}", err.message());
    }

    #[test]
    fn join_notes_vacio_es_none() {
        assert_eq!(join_notes(Vec::new()), None);
        assert_eq!(
            join_notes(vec!["a".to_owned(), "b".to_owned()]),
            Some("a; b".to_owned())
        );
    }

    // ---- tools SIN red (BotServer real, sin conectar: current=None / peek
    // vacío; TODO lo que toque la red es cobertura live de la ola siguiente)
    // ----

    /// `server_connect` a un servidor NUEVO sin key: error VISIBLE que
    /// explica la privilege key — y NADA se conectó ni se creó perfil.
    #[tokio::test]
    async fn server_connect_sin_key_en_servidor_nuevo_es_error_visible() {
        let tmp = TempDir::nuevo("connect-sin-key");
        let manager = Arc::new(ProfileManager::open(tmp.ruta()).expect("abrir perfiles"));
        let server = BotServer::new(String::new(), Arc::clone(&manager));

        let Err(error) = server
            .server_connect(Parameters(ServerConnectArgs {
                host: "203.0.113.10".to_owned(),
                port: None,
                privilege_key: None,
                name: None,
                nickname_prefix: None,
                client_mode: None,
            }))
            .await
        else {
            panic!("sin key debe fallar antes de tocar la red");
        };
        let msg = error.message();
        assert!(msg.contains("privilege key"), "mensaje: {msg}");
        assert!(msg.contains("token_create"), "accionable: {msg}");
        assert!(msg.contains("Spanish"), "bilingüe: {msg}");

        // Sin efectos: ni perfil creado ni selección hecha.
        assert!(manager.profile_names().is_empty());
        assert!(manager.current().is_none());
        assert_eq!(manager.connect_count(), 0, "jamás se intentó conectar");
    }

    /// `server_connect` con host vacío: error visible sin tocar nada.
    #[tokio::test]
    async fn server_connect_host_vacio_error_visible() {
        let tmp = TempDir::nuevo("connect-host-vacio");
        let manager = Arc::new(ProfileManager::open(tmp.ruta()).expect("abrir perfiles"));
        let server = BotServer::new(String::new(), Arc::clone(&manager));
        let Err(error) = server
            .server_connect(Parameters(ServerConnectArgs {
                host: "   ".to_owned(),
                port: None,
                privilege_key: None,
                name: None,
                nickname_prefix: None,
                client_mode: None,
            }))
            .await
        else {
            panic!("host vacío debe fallar");
        };
        assert!(error.message().contains("empty"), "{}", error.message());
    }

    /// MAJOR 3 (review 0.3.0): `nickname_prefix` inválido — vacío (o sólo
    /// blancos) o con nickname resultante de más de 30 caracteres — falla
    /// como ToolError claro ANTES de tocar la red (`connect_count == 0`,
    /// ningún perfil creado), también en el camino REUTILIZAR.
    #[tokio::test]
    async fn server_connect_valida_el_nickname_antes_de_enrolar() {
        // ---- camino ENROL (servidor nuevo con key): prefijo vacío ----
        let tmp = TempDir::nuevo("connect-nickname-vacio");
        let manager = Arc::new(ProfileManager::open(tmp.ruta()).expect("abrir perfiles"));
        let server = BotServer::new(String::new(), Arc::clone(&manager));
        let Err(error) = server
            .server_connect(Parameters(ServerConnectArgs {
                host: "203.0.113.10".to_owned(),
                port: Some(5050),
                privilege_key: Some("KEY-VALIDA".to_owned()),
                name: Some("srv-nick".to_owned()),
                nickname_prefix: Some("   ".to_owned()),
                client_mode: None,
            }))
            .await
        else {
            panic!("prefijo vacío debe fallar antes de la red");
        };
        let msg = error.message();
        assert!(
            msg.contains("nickname") && msg.contains("empty") && msg.contains("vacío"),
            "mensaje claro y bilingüe: {msg}"
        );
        assert_eq!(
            manager.connect_count(),
            0,
            "jamás se intentó conectar con el prefijo inválido"
        );
        assert!(manager.profile_names().is_empty(), "sin perfil creado");

        // ---- camino ENROL: prefijo de 25 chars (nickname de 34 > 30) ----
        let Err(error) = server
            .server_connect(Parameters(ServerConnectArgs {
                host: "203.0.113.10".to_owned(),
                port: Some(5050),
                privilege_key: Some("KEY-VALIDA".to_owned()),
                name: Some("srv-nick".to_owned()),
                nickname_prefix: Some("a".repeat(25)),
                client_mode: None,
            }))
            .await
        else {
            panic!("prefijo de 25 chars debe fallar antes de la red");
        };
        let msg = error.message();
        assert!(
            msg.contains("too long") && msg.contains("30") && msg.contains("Shorten"),
            "mensaje accionable con el límite: {msg}"
        );
        assert!(msg.contains("Acorta"), "bilingüe (parte ES): {msg}");
        assert_eq!(
            manager.connect_count(),
            0,
            "el prefijo largo tampoco toca la red"
        );

        // ---- camino REUTILIZAR: perfil conocido + prefijo inválido ----
        std::fs::write(
            tmp.ruta().join("profiles.toml"),
            "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\n",
        )
        .expect("escribir profiles.toml");
        let manager = Arc::new(ProfileManager::open(tmp.ruta()).expect("reabrir perfiles"));
        let server = BotServer::new(String::new(), Arc::clone(&manager));
        let Err(error) = server
            .server_connect(Parameters(ServerConnectArgs {
                host: "teaspeak".to_owned(),
                port: Some(9987),
                privilege_key: None,
                name: None,
                nickname_prefix: Some("x".repeat(25)),
                client_mode: None,
            }))
            .await
        else {
            panic!("reuse con prefijo inválido debe fallar antes del switch");
        };
        assert!(
            error.message().contains("too long"),
            "mismo criterio en REUSE: {}",
            error.message()
        );
        assert_eq!(
            manager.connect_count(),
            0,
            "el fallo del prefijo ocurre ANTES de conectar (reuse)"
        );
    }

    /// `server_disconnect` SIN conexión y SIN perfil: `disconnected:false`,
    /// sin reporte, con la nota de reconexión automática (y sin evento: no
    /// hay perfil donde escribirlo).
    #[tokio::test]
    async fn server_disconnect_sin_nada_responde_disconnected_false() {
        let tmp = TempDir::nuevo("disconnect-sin-nada");
        let manager = Arc::new(ProfileManager::open(tmp.ruta()).expect("abrir perfiles"));
        let server = BotServer::new(String::new(), Arc::clone(&manager));

        let out = server.server_disconnect().await.expect("sin conexión");
        assert!(!out.0.disconnected);
        assert!(out.0.profile.is_none());
        assert!(out.0.report.is_none());
        assert!(
            out.0.note.contains("nothing was connected")
                && out.0.note.contains("reconnects automatically"),
            "nota EN: {}",
            out.0.note
        );
        assert!(
            out.0.note.contains("reconecta solo"),
            "nota ES: {}",
            out.0.note
        );
        // Sin perfil actual no hay audit.jsonl creado.
        assert!(!data::audit_file(tmp.ruta(), "none").exists());
    }

    /// `server_disconnect` con perfil SELECCIONADO pero sin conexión: escribe
    /// el evento `{connected:false}` en el `audit.jsonl` del perfil actual
    /// (abriéndolo directamente) y responde `disconnected:false`.
    #[tokio::test]
    async fn server_disconnect_con_perfil_seleccionado_audita_connected_false() {
        let tmp = TempDir::nuevo("disconnect-perfil-sin-conexion");
        std::fs::write(
            tmp.ruta().join("profiles.toml"),
            "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\n",
        )
        .expect("escribir profiles.toml");
        let manager = Arc::new(ProfileManager::open(tmp.ruta()).expect("abrir perfiles"));
        let server = BotServer::new("local".to_owned(), Arc::clone(&manager));
        assert_eq!(manager.current().as_deref(), Some("local"));

        let out = server.server_disconnect().await.expect("sin conexión");
        assert!(!out.0.disconnected);
        assert_eq!(out.0.profile, None, "sin conexión no hay perfil cerrado");

        // El evento {connected:false} quedó en el audit.jsonl del perfil.
        let audit = data::audit_file(tmp.ruta(), "local");
        let content = std::fs::read_to_string(&audit).expect("audit.jsonl escrito");
        assert!(
            content.contains("\"connected\":false"),
            "evento sin conexión: {content}"
        );
        assert!(
            content.contains("\"tool\":\"server_disconnect\""),
            "tool del evento: {content}"
        );
    }

    /// La salida de `server_connect` NO tiene campo para la key y los
    /// campos del camino nuevo serializan planos (sanity de la forma).
    #[tokio::test]
    async fn salida_server_connect_serializa_sin_key() {
        // La estructura no expone la key: se comprueba serializando la forma
        // completa con un estado no trivial construido a mano (sin conexión:
        // los campos del enrol nuevo salen con skip cuando son None).
        let tmp = TempDir::nuevo("salida-shape");
        let manager = Arc::new(ProfileManager::open(tmp.ruta()).expect("abrir perfiles"));
        let server = BotServer::new(String::new(), Arc::clone(&manager));
        let _ = server; // la forma se valida en schema.rs; aquí el canario:
        const KEY_CANARIA: &str = "KEY-CANARIA-de-prueba-4f3a";
        let args = serde_json::json!({
            "host": "203.0.113.10",
            "port": 5050,
            "privilege_key": KEY_CANARIA
        });
        let parsed: ServerConnectArgs =
            serde_json::from_value(args).expect("el Args acepta la key (es su entrada)");
        assert_eq!(parsed.privilege_key.as_deref(), Some(KEY_CANARIA));
        // El OUTPUT no puede llevarla: no existe campo — la prueba estructural
        // es que `ServerConnectOutput` sólo serializa sus campos conocidos.
        let out = ServerConnectOutput {
            connected: true,
            already: false,
            profile: "p".to_owned(),
            host: "h".to_owned(),
            port: 1,
            mode_used: "teaspeak".to_owned(),
            state: format!("{:?}", ConnState::Connected),
            protected_server_groups: vec![9],
            granted_groups: Some(Vec::new()),
            warnings: None,
            note: None,
            switched_from: None,
            switch_report: None,
        };
        let text = serde_json::to_string(&out).expect("serializa");
        assert!(!text.contains(KEY_CANARIA), "el output jamás lleva la key");
        assert!(text.contains("\"connected\":true"), "{text}");
        assert!(!text.contains("\"note\""), "None se salta: {text}");
    }
}
