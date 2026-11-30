//! Escenarios de probes (tarea 4.3 del plan, cierra la FASE 4): un caso
//! [`ScenarioCase`] dice qué grupos recibe una probe, qué acciones intenta
//! con su conexión propia y qué se espera de cada una; [`run_case`] /
//! [`run_scenario`] los ejecutan y devuelven la tabla esperado-vs-real
//! ([`ScenarioResult`], serializable para la IA — D10). [`ScenarioCase`] es
//! la superficie JSON que Fase 5 expone como entrada de `probe_run`.
//!
//! Fase 2 del plan de rendimiento: cada caso publica UNA línea
//! `tracing::info!` (target `perf`, mensaje `probe_case`) con el desglose de
//! tiempos por fase ([`ProbeTimings`]) — observación PURA: el resultado, la
//! tabla y el esquema de `probe_run` no cambian.
//!
//! # Reparto puro/impuro (patrón 4.2)
//!
//! * PURO (unit sin conexión): [`evaluate`] (veredictos + expectativas →
//!   [`ScenarioResult`]), [`action_summary`], [`expected_for`],
//!   [`matches_expectation`], [`channel_paths`], [`scenario_suffix`] /
//!   [`target_suffix`] (nicknames actor/target) y [`scratch_group_name`]
//!   (G5 de antemano), [`actions_respect_test_prefix`] (G5 de los nombres
//!   del caso), [`action_server_group_ref`] (materia del G4 de acciones,
//!   Fase 2), [`setup_failure_result`] y el bilingüismo de
//!   [`ScenarioResult::render_table`] / [`render_table_es`].
//! * IMPURO: [`run_case`] compone spawn → asignación de grupos (G4) → grupo
//!   de canal opcional → [`ActionCtx`] (el caller de `run_action` es este
//!   módulo) → acciones en serie ([`run_action`], 4.2) → [`evaluate`] →
//!   limpieza SIEMPRE. Con `target`/`scratch_group` del caso añade, en
//!   orden: concurrencia ≥ 2 → G4 del target → spawn del TARGET (sufijo
//!   propio) → sus grupos/canal → grupo scratch (crear + registrar en el
//!   libro contable) → … y la limpieza recoge actor → target → scratch.
//!   Los fallos de setup de CUALQUIERA de esos pasos son UNA fila
//!   `"(setup)"` fallida. Las acciones de rangos/permisos de la FASE 2
//!   (`AddToServerGroup`, `SetClientPermission`, …) actúan sobre el cldbid
//!   del target y el sgid del scratch, que viajan al [`ActionCtx`]; sus
//!   grupos de server se pre-validan con G4 ANTES de spawnear.
//!
//! # Contrato con el caller (Fase 5 / tests live)
//!
//! * Los grupos y canales que el caso cita DEBEN existir: quien llama los
//!   crea ANTES; el escenario solo ASIGNA grupos y PRUEBA acciones.
//! * Los nombres de `CreateChannel` DEBEN llevar el prefijo `[mcp-test]`
//!   (G5): [`run_case`] lo valida con [`actions_respect_test_prefix`] ANTES
//!   de spawnear (fallo → UNA fila `"(setup)"`, nada que limpiar) y la tool
//!   `probe_run` de 5.6 valida con la MISMA helper. `run_action` /
//!   `Probe::exec` siguen CRUDOS por diseño (doc de 4.2): la validación
//!   vive en el runner del escenario y en la tool — los únicos dos callers
//!   de un caso.
//! * Limpieza garantizada: las probes (actor Y target) se limpian SIEMPRE
//!   (éxito, fila fallida por G4/G5/setup o error), en orden actor →
//!   target, y el grupo scratch se borra con force=1 al final. Los canales
//!   que una acción `CreateChannel` crea se siguen AQUÍ con
//!   [`ProbeManager::track_channel`] (este módulo es el caller de 4.2 y el
//!   tracking es parte de sus deberes documentados) para que el cleanup
//!   los borre hijos primero; el scratch se sigue con
//!   [`ProbeManager::track_scratch_group`] para el barrido si el proceso
//!   muere antes.
//! * "Hablar" (plan 4.2) NO se añade como fila de escenario: [`compute_speak`]
//!   queda disponible para el caller directamente; [`ScenarioAction::RequestTalkPower`]
//!   SÍ es acción de escenario (veredicto `Computed`, no toca la red).
//! * `ProbeAction` (4.2) NO es `Serialize` (no es superficie JSON): el caso
//!   usa el espejo serializable [`ScenarioAction`] con las MISMAS variantes
//!   y `From<ScenarioAction> for ProbeAction`. Nada de 4.2 cambió.
//!
//! # Errores y filas (qué es `Err` y qué es una fila fallida)
//!
//! * ANTES del spawn (nada que limpiar): el chequeo G5 de los nombres de
//!   `CreateChannel` → UNA fila fallida `Ok(…)`; [`manager.spawn`](ProbeManager::spawn)
//!   falla → `Err([`ProbeError`])`.
//! * Tras el spawn, TODO queda en el [`ScenarioResult`] (con cleanup igual):
//!   G4 al asignar grupos u otro fallo de setup → UNA fila fallida que
//!   explica la causa (`"(setup)"`); los fallos de cleanup se reportan por
//!   `tracing` y la entrada queda en `probes_state.json` para el barrido de
//!   4.1 (nunca se pierde un probe).
//! * Los veredictos de acciones NUNCA son `Err`: el Error del server ES el
//!   experimento (2568/768/…), [`ProbeOutcome::Error`] en la fila.
//!
//! # Traducción por catálogo (plan 4.3)
//!
//! El `perm` de una fila DENIED sale del `failed_permid` resuelto por
//! `perm_names` (4.2) y se CANONIZA contra el [`CatalogView`] del caller:
//! grafía del catálogo si existe, normalización U+0332 si no (D6).

use std::collections::HashMap;

use bed_conn::error::TsError;

use crate::api::{ApiError, ServerApi};
use crate::catalog::{Catalog, CatalogView};
use crate::guards::{GuardConfig, GuardedApi};
use crate::model::{Channel, GroupKind};
use crate::probe::actions::{ActionCtx, ProbeAction, ProbeOutcome, max_group_perm, run_action};
use crate::probe::manager::{Probe, ProbeManager};
use crate::resolve::{ChannelRef, GroupRef, resolve_channel, resolve_group};

use super::{ProbeError, check_g4};

/// Máximo de caracteres del SUFIJO de nickname de un caso (el formato D9
/// `"{prefix} (TESTER-{suffix})"` debe caber en 30 con cualquier prefijo).
const MAX_SUFFIX_CHARS: usize = 12;

// ---------------------------------------------------------------- casos ----

/// Un caso de prueba: qué grupos tiene la probe, qué acciones intenta, qué
/// se espera. Serializable: es la entrada de `probe_run` (Fase 5).
///
/// Los grupos y canales citados DEBEN existir: quien llama los crea ANTES
/// (el escenario no crea entidades, ver la doc del módulo). EXCEPCIÓN: el
/// grupo scratch ([`ScenarioCase::scratch_group`]) lo crea y lo borra el
/// runner.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScenarioCase {
    /// Nombre del caso (informative; de aquí sale el sufijo del nickname,
    /// saneado por [`scenario_suffix`]).
    pub name: String,
    /// sgids que la probe recibe ANTES de correr (vía
    /// [`Probe::assign_groups`]; G4 rechaza los protegidos — queda como fila
    /// fallida, no como `Err`).
    pub as_server_groups: Vec<u32>,
    /// Grupo de canal `(cgid, ruta de canal)` opcional que se asigna al
    /// probe antes de correr (`setclientchannelgroup` por cldbid).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_channel_group: Option<(u32, String)>,
    /// Segunda probe desechable — el "otro bot" — sobre la que las acciones
    /// de rangos/permisos actuarán (Fase 2: `grant`/`revoke` de rangos).
    /// HOY (Fase 1) sólo se PREPARA (spawn con sufijo propio, sus grupos
    /// G4-checkeados) y se LIMPIA; sin ella el caso corre idéntico a antes.
    /// El perfil debe permitir `probe_concurrency >= 2` (actor y target
    /// viven SIMULTÁNEOS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ScenarioTarget>,
    /// Grupo de server TEMPORAL que el runner crea con la admin al empezar
    /// el caso y BORRA SIEMPRE al final (`servergroupdel force=1`), para
    /// probar ediciones de permisos de grupo sin tocar grupos reales. Con
    /// `copy_from` nace de una copia (la GuardedApi aplica G2 al origen
    /// protegido — mismo error que vería `group_create`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch_group: Option<ScenarioScratch>,
    /// Acciones que la probe intenta EN SERIE con su conexión propia.
    pub actions: Vec<ScenarioAction>,
    /// Expectativa por acción (misma longitud que `actions`, o una sola que
    /// aplica a todas).
    pub expect: Expect,
}

/// La probe TARGET de un caso: el "otro bot" desechable que recibe los
/// cambios de rangos/permisos (Fase 2). Fase 1 sólo lo prepara y limpia.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScenarioTarget {
    /// sgids que el TARGET recibe ANTES de correr (mismo trato G4 que el
    /// actor: protegido → fila `(setup)`, jamás se conecta). Default vacío:
    /// `target: {}` en el JSON es un target "pelado" (sólo existe para
    /// recibir las acciones de rangos/permisos).
    #[serde(default)]
    pub as_server_groups: Vec<u32>,
    /// Grupo de canal `(cgid, ruta de canal)` opcional que se asigna al
    /// TARGET antes de correr (igual que el actor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_channel_group: Option<(u32, String)>,
}

/// Grupo de server scratch del caso: creado por el runner con la admin y
/// borrado SIEMPRE al final (éxito o fallo), registrado en
/// `probes_state.json` entre medias (el barrido lo elimina si el proceso
/// muere).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScenarioScratch {
    /// Grupo origen a COPIAR (id o nombre exacto) — la copia hereda sus
    /// permisos (`servergroupcopy`). Un origen PROTEGIDO (Server Admin) se
    /// rechaza con G2, igual que haría la tool `group_create`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_from: Option<String>,
}

/// Acción de escenario: espejo SERIALIZABLE de [`ProbeAction`] (4.2), con
/// exactamente las mismas variantes y semántica. `ProbeAction` no lleva
/// serde derives (no es superficie JSON) y actions.rs no es de esta tarea:
/// `From<ScenarioAction> for ProbeAction` hace el puente sin costo.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ScenarioAction {
    /// Cambiarse al canal (self-`clientmove`; contraseña → `cpw=`).
    JoinChannel {
        path: String,
        password: Option<String>,
    },
    /// Crear canal (`channelcreate`); el nombre DEBE llevar `[mcp-test]`
    /// (G5: lo valida el runner del escenario con
    /// [`actions_respect_test_prefix`] antes de spawnear, y la tool
    /// `probe_run` de 5.6 con la misma helper).
    CreateChannel {
        name: String,
        parent: Option<String>,
        permanent: bool,
    },
    /// Editar propiedades de canal (`channeledit`); `topic: None` → error de
    /// construcción sin viajar (veredicto `Error{id: 0}`).
    EditChannel { path: String, topic: Option<String> },
    /// Borrar canal (`channeldelete force=0`, conservador).
    DeleteChannel { path: String },
    /// Moverse a otro canal (self-`clientmove`, sin contraseña).
    MoveTo { path: String },
    /// Mensaje al canal donde está la probe (`sendtextmessage targetmode=1`).
    SendChannelMessage { text: String },
    /// Pedir talk power — SE CALCULA (`Computed` según
    /// `b_client_request_talk_power` de los grupos de la probe), no se
    /// intenta: la petición real es un paquete de voz que este bot no envía.
    RequestTalkPower,
    /// Listar archivos del canal (`channelfilelist`).
    ListFiles { path: String },
    /// Añadir la probe TARGET a un grupo de server (`servergroupaddclient`;
    /// Fase 2). `group` acepta nombre exacto o id numérico (el runner lo
    /// resuelve contra el listado de la admin en el ctx); sin `target` →
    /// `Error{id: 0}` sin red. G4: un grupo PROTEGIDO se rechaza ANTES de
    /// spawnear (fila `(setup)`); la denegación real (2568) nombra la
    /// compuerta 202 o el poder 177 (F0: semántica `>=`); re-asignar un
    /// grupo ya asignado responde 531 (fila Error).
    AddToServerGroup {
        /// EN: server group (exact name or numeric id). ES: grupo de
        /// servidor (nombre exacto o id numérico).
        group: String,
    },
    /// Quitar a la probe TARGET de un grupo de server (`servergroupdelclient`;
    /// Fase 2). Misma resolución, compuertas y G4 que [`ScenarioAction::AddToServerGroup`].
    RemoveFromServerGroup {
        /// EN: server group (exact name or numeric id). ES: grupo de
        /// servidor (nombre exacto o id numérico).
        group: String,
    },
    /// Ponerle un grupo de CANAL a la probe TARGET en un canal
    /// (`setclientchannelgroup`; Fase 2). F0: compuerta 185. El `path` se
    /// resuelve igual que en las acciones de canal (rutas existentes).
    SetChannelGroup {
        /// EN: channel group (exact name or numeric id). ES: grupo de canal
        /// (nombre exacto o id numérico).
        group: String,
        /// EN: channel path (must exist). ES: ruta del canal (debe existir).
        path: String,
    },
    /// Escribir UN permiso en la fila de DB de la probe TARGET
    /// (`clientaddperm`; Fase 2). El nombre se normaliza (U+0332, D6) y NO
    /// se valida contra el catálogo: un desconocido responde 2562 (es el
    /// experimento). JAMÁS se envía la mitad grant (bit 0x8000 — F0 0.3).
    SetClientPermission {
        /// EN: permission name (permsid). ES: nombre del permiso (permsid).
        name: String,
        /// EN: value to write. ES: valor a escribir.
        value: i64,
    },
    /// Escribir UN permiso en el grupo SCRATCH del caso (`servergroupaddperm
    /// sgid=<scratch>`; Fase 2); sin `scratch_group` → `Error{id: 0}` sin
    /// red. F0: techo GLOBAL de valor = `i_permission_modify_power` del
    /// actor (2568/197 al escribir por encima en GRUPOS).
    SetGroupPermission {
        /// EN: permission name (permsid). ES: nombre del permiso (permsid).
        name: String,
        /// EN: value to write. ES: valor a escribir.
        value: i64,
    },
}

impl From<ScenarioAction> for ProbeAction {
    fn from(action: ScenarioAction) -> Self {
        match action {
            ScenarioAction::JoinChannel { path, password } => {
                ProbeAction::JoinChannel { path, password }
            }
            ScenarioAction::CreateChannel {
                name,
                parent,
                permanent,
            } => ProbeAction::CreateChannel {
                name,
                parent,
                permanent,
            },
            ScenarioAction::EditChannel { path, topic } => ProbeAction::EditChannel { path, topic },
            ScenarioAction::DeleteChannel { path } => ProbeAction::DeleteChannel { path },
            ScenarioAction::MoveTo { path } => ProbeAction::MoveTo { path },
            ScenarioAction::SendChannelMessage { text } => ProbeAction::SendChannelMessage { text },
            ScenarioAction::RequestTalkPower => ProbeAction::RequestTalkPower,
            ScenarioAction::ListFiles { path } => ProbeAction::ListFiles { path },
            ScenarioAction::AddToServerGroup { group } => ProbeAction::AddToServerGroup { group },
            ScenarioAction::RemoveFromServerGroup { group } => {
                ProbeAction::RemoveFromServerGroup { group }
            }
            ScenarioAction::SetChannelGroup { group, path } => {
                ProbeAction::SetChannelGroup { group, path }
            }
            ScenarioAction::SetClientPermission { name, value } => {
                ProbeAction::SetClientPermission { name, value }
            }
            ScenarioAction::SetGroupPermission { name, value } => {
                ProbeAction::SetGroupPermission { name, value }
            }
        }
    }
}

/// Expectativa del caso: una sola para todas las acciones o una por acción
/// (en el MISMO orden que `actions`; una lista más corta deja las filas sin
/// expectativa como `NOT RUN` fallidas — ver [`expected_for`]).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum Expect {
    /// La misma expectativa aplica a TODAS las acciones del caso.
    All(ExpectedOutcome),
    /// Una expectativa por acción, en orden.
    Per(Vec<ExpectedOutcome>),
}

/// Qué se espera de una acción.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExpectedOutcome {
    /// El server debe aceptar.
    Allowed,
    /// El server debe denegar con 2568 (la fila lleva el permiso que faltó).
    Denied,
    /// Cualquier veredicto sirve (la fila documenta lo que pasó).
    Any,
}

// ----------------------------------------------------------- resultados ----

/// Veredicto de una acción listo para la fila (intermedio de [`evaluate`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionResult {
    /// Resumen compacto EN de la acción ([`action_summary`]).
    pub action_summary: String,
    /// Qué se esperaba.
    pub expected: ExpectedOutcome,
    /// Qué pasó (Display compacto EN del veredicto de 4.2).
    pub actual: ProbeOutcomeDisplay,
    /// ¿La expectativa se cumplió?
    pub pass: bool,
}

/// Veredicto serializable de una acción (para la IA — D10): etiqueta
/// compacta + el Display EN completo de 4.2 + el permiso que denegó.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProbeOutcomeDisplay {
    /// `ALLOWED` | `DENIED` | `ERROR` | `COMPUTED_ALLOWED` | `COMPUTED_DENIED`.
    pub verdict: String,
    /// Display EN completo del [`ProbeOutcome`] (detalle/mensaje del server —
    /// texto untrusted en la capa tool).
    pub detail: String,
    /// Permiso que denegó (solo `Denied`; ya canonizado contra el catálogo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perm: Option<String>,
}

impl From<&ProbeOutcome> for ProbeOutcomeDisplay {
    fn from(outcome: &ProbeOutcome) -> Self {
        let verdict = match outcome {
            ProbeOutcome::Allowed { .. } => "ALLOWED",
            ProbeOutcome::Denied { .. } => "DENIED",
            ProbeOutcome::Error { .. } => "ERROR",
            ProbeOutcome::Computed { allowed: true, .. } => "COMPUTED_ALLOWED",
            ProbeOutcome::Computed { allowed: false, .. } => "COMPUTED_DENIED",
        };
        Self {
            verdict: verdict.to_owned(),
            detail: outcome.to_string(),
            perm: match outcome {
                ProbeOutcome::Denied { perm, .. } => perm.clone(),
                _ => None,
            },
        }
    }
}

impl std::fmt::Display for ProbeOutcomeDisplay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.detail)
    }
}

/// Fila serializable de la tabla (para la IA — D10): Strings planos.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScenarioResultRow {
    /// Resumen compacto EN de la acción intentada.
    pub action: String,
    /// Qué se esperaba (`ALLOWED` | `DENIED` | `ANY`).
    pub expected: String,
    /// Qué pasó (Display EN del veredicto, o `NOT RUN …`).
    pub actual: String,
    /// Permiso que denegó (solo filas DENIED; canonizado por catálogo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perm: Option<String>,
    /// ¿La expectativa se cumplió?
    pub pass: bool,
}

/// Resultado de UN caso: filas + veredicto global (todas las filas pasan y
/// hay al menos una — un caso que no verifica nada no "pasa").
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScenarioResult {
    /// Nombre del caso ([`ScenarioCase::name`]).
    pub case: String,
    /// Una fila por acción intentada (o la fila `"(setup)"` si el setup
    /// falló antes de correr acciones).
    pub rows: Vec<ScenarioResultRow>,
    /// ¿Todas las filas pasaron?
    pub pass: bool,
}

impl ScenarioResult {
    /// Tabla compacta EN para la IA (D10): una línea por fila + RESUMEN.
    #[must_use]
    pub fn render_table(&self) -> String {
        let mut out = String::new();
        for row in &self.rows {
            out.push_str(&format!(
                "case '{}' | action {} | expected {} | actual {} | {}\n",
                self.case,
                row.action,
                row.expected,
                row.actual,
                if row.pass { "PASS" } else { "FAIL" },
            ));
        }
        let passed = self.rows.iter().filter(|row| row.pass).count();
        out.push_str(&format!(
            "SUMMARY: case '{}' — {} ({passed}/{} actions)\n",
            self.case,
            if self.pass { "PASS" } else { "FAIL" },
            self.rows.len(),
        ));
        out
    }

    /// Igual en ES (etiquetas ES — D10); el contenido de `actual` queda EN
    /// (son mensajes del server).
    #[must_use]
    pub fn render_table_es(&self) -> String {
        let mut out = String::new();
        for row in &self.rows {
            out.push_str(&format!(
                "caso '{}' | acción {} | esperado {} | real {} | {}\n",
                self.case,
                row.action,
                expected_label_es_of(&row.expected),
                row.actual,
                if row.pass { "OK" } else { "FALLA" },
            ));
        }
        let passed = self.rows.iter().filter(|row| row.pass).count();
        out.push_str(&format!(
            "RESUMEN: caso '{}' — {} ({passed}/{} acciones)\n",
            self.case,
            if self.pass { "OK" } else { "FALLA" },
            self.rows.len(),
        ));
        out
    }
}

/// Etiqueta EN de una expectativa (la que queda en la fila serializable).
fn expected_label_en(expected: ExpectedOutcome) -> &'static str {
    match expected {
        ExpectedOutcome::Allowed => "ALLOWED",
        ExpectedOutcome::Denied => "DENIED",
        ExpectedOutcome::Any => "ANY",
    }
}

/// Etiqueta ES a partir de la etiqueta EN guardada en la fila.
fn expected_label_es_of(en: &str) -> &'static str {
    match en {
        "ALLOWED" => "PERMITIDO",
        "DENIED" => "DENEGADO",
        _ => "CUALQUIERA",
    }
}

// ------------------------------------------------------------- runner ----

/// Desglose de tiempos de UN caso de escenario (Fase 2 del plan de
/// rendimiento): se publica como UNA línea `tracing` (target `perf`, nivel
/// `info`, mensaje `probe_case`) al terminar el caso — mismo target/estilo
/// que [`crate::snapshot::CaptureTimings`] para filtrarlas juntas con
/// `RUST_LOG=perf=info`. Observación PURA: no cambia el resultado, la tabla
/// ni el esquema de `probe_run`.
#[derive(Debug, Default, Clone, Copy)]
struct ProbeTimings {
    /// EN: full wall of the ACTOR spawn (semaphore + bookkeeping + connect
    /// WITH 521/530 retries and pauses + cldbid read).
    /// ES: wall completo del spawn del ACTOR (semáforo + registro + conexión
    /// CON reintentos 521/530 y pausas + lectura del cldbid) — el sospechoso
    /// principal del plan.
    connect_ms: u64,
    /// EN: full wall of the TARGET spawn (0 if the case has no target).
    /// ES: wall completo del spawn del TARGET (0 si el caso no lleva target).
    target_connect_ms: u64,
    /// EN: scratch group creation (and `copy_from`, if any) + tracking.
    /// ES: creación del grupo scratch (y `copy_from` si lo hay) + registro.
    scratch_ms: u64,
    /// EN: the rest of the case preparation: pre-spawn validations (G5, G4),
    /// group/channel-group assignment (actor AND target) and the action ctx.
    /// ES: el resto de la preparación del caso: validaciones pre-spawn
    /// (G5, G4), asignación de grupos de server y grupo de canal (actor Y
    /// target) y el ctx de acciones.
    setup_ms: u64,
    /// EN: execution of the case's actions, in series.
    /// ES: ejecución de las acciones del caso, en serie.
    actions_ms: u64,
    /// EN: guaranteed cleanup of the case (probes + scratch group).
    /// ES: limpieza garantizada del caso (probes + grupo scratch).
    cleanup_ms: u64,
    /// EN: full wall of the case.
    /// ES: wall completo del caso (las fases NO lo suman exacto: queda el
    /// hueco pura local — evaluación y serialización).
    total_ms: u64,
    /// EN: number of actions of the case. ES: número de acciones del caso.
    actions: u64,
    /// EN: connect attempts consumed by the ACTOR (0 if the spawn failed).
    /// ES: intentos de conexión consumidos por la ACTORA (0 si el spawn
    /// falló: la fábrica no devuelve stats en el `Err`).
    retries: u64,
    /// EN: did the case NOT pass (failed row/setup or spawn `Err`)?
    /// ES: ¿el caso NO pasó (fila/setup fallida o spawn en `Err`)?
    failed: bool,
}

impl ProbeTimings {
    /// ms redondeados de un tramo (misma convención que `CaptureTimings`).
    fn ms(d: std::time::Duration) -> u64 {
        (d.as_micros() + 500) as u64 / 1000
    }
}

/// Corre UN caso con una probe NUEVA (y, si el caso lo pide, un TARGET y un
/// grupo scratch) y devuelve la tabla. El caller creó antes los grupos y
/// canales que el caso cita; TODO lo que el runner crea se limpia al final
/// SIEMPRE (éxito o fallo), en orden: actor probe → target probe → grupo
/// scratch.
///
/// Fase 2 del plan de rendimiento: al terminar publica UNA línea `tracing`
/// (target `perf`, mensaje `probe_case`) con el desglose de tiempos por fase
/// ([`ProbeTimings`]) — observación pura: ni el resultado ni la tabla
/// cambian.
///
/// Antes de spawnear NADA valida lo puro y lo resoluble offline: el G5 de
/// los nombres ([`actions_respect_test_prefix`] con la config del admin),
/// el G4 de los GRUPOS que las acciones de rangos conceden al target —
/// resueltos contra el listado de la admin (nombres) o parseados (ids
/// numéricos)— y, si hay target, la concurrencia del perfil (≥ 2: actor y
/// target viven SIMULTÁNEOS) y el G4 de los grupos del target — un caso
/// inválido devuelve UNA fila `"(setup)"` fallida y NUNCA conecta una probe.
///
/// Orden completo (los fallos de setup = UNA fila `"(setup)"` fallida):
/// G5 → G4 de los grupos de las acciones → concurrencia → G4 del target →
/// spawn del TARGET → sus grupos/canal → grupo scratch (crear + registrar)
/// → spawn del ACTOR → sus grupos/canal → acciones → evaluación → limpieza.
///
/// # Errors
/// Solo falla el spawn (target o actor) → `Err` ([`ProbeError`]); incluso
/// entonces se limpia TODO lo ya creado antes de propagar (el contrato
/// sigue siendo "Err ⇔ nada que limpiar"). Todo lo que falla DESPUÉS de un
/// spawn queda como fila fallida del [`ScenarioResult`] (G4 incluido; ver
/// la doc del módulo).
pub async fn run_case<T: ServerApi + 'static>(
    manager: &ProbeManager<T>,
    api: &GuardedApi<T>,
    case: &ScenarioCase,
    view: &CatalogView,
) -> Result<ScenarioResult, ProbeError> {
    // Fase 2 del plan de rendimiento: cronometrar el caso entero y publicar
    // UNA línea `perf` al salir (TAMBIÉN en los caminos de error — por eso
    // el cuerpo vive en `run_case_timed` y la línea va aquí).
    let total = std::time::Instant::now();
    let mut perf = ProbeTimings::default();
    let outcome = run_case_timed(manager, api, case, view, &mut perf).await;
    perf.total_ms = ProbeTimings::ms(total.elapsed());
    perf.actions = u64::try_from(case.actions.len()).unwrap_or(u64::MAX);
    perf.failed = match &outcome {
        Err(_) => true,
        Ok(result) => !result.pass,
    };
    tracing::info!(
        target: "perf",
        case = %case.name,
        total_ms = perf.total_ms,
        connect_ms = perf.connect_ms,
        target_connect_ms = perf.target_connect_ms,
        scratch_ms = perf.scratch_ms,
        setup_ms = perf.setup_ms,
        actions_ms = perf.actions_ms,
        cleanup_ms = perf.cleanup_ms,
        actions = perf.actions,
        retries = perf.retries,
        failed = perf.failed,
        "probe_case"
    );
    outcome
}

/// Cuerpo de [`run_case`] con la medición (`&mut ProbeTimings`): la MISMA
/// secuencia y veredictos de siempre — solo añade los `Instant` de cada fase.
/// Ver la doc de [`run_case`] para el contrato completo.
async fn run_case_timed<T: ServerApi + 'static>(
    manager: &ProbeManager<T>,
    api: &GuardedApi<T>,
    case: &ScenarioCase,
    view: &CatalogView,
    perf: &mut ProbeTimings,
) -> Result<ScenarioResult, ProbeError> {
    // Validaciones pre-spawn (G5 + G4 de los grupos de las acciones +
    // concurrencia + G4 del target): TODO cuenta como setup del caso.
    let section = std::time::Instant::now();
    // G5 ANTES del spawn (nada que limpiar): en modo test, todo nombre de
    // CreateChannel del caso debe llevar el prefijo. Igual que el G4 de los
    // grupos: UNA fila fallida "(setup)", NO un Err.
    if let Err(cause) = actions_respect_test_prefix(api.config(), &case.actions) {
        perf.setup_ms += ProbeTimings::ms(section.elapsed());
        return Ok(setup_failure_result(
            &case.name,
            "validate action names (G5)",
            &cause,
        ));
    }

    // G4 de los GRUPOS que las ACCIONES de rangos conceden/quitan (Fase 2,
    // pre-spawn: nada conecta una probe condenada). Los nombres se resuelven
    // ONLINE contra el listado de la admin (nada que limpiar si la lectura
    // falla: fila setup fail-closed); un grupo que NO existe no es G4 — eso
    // sale como fila Error de la acción (el experimento), no como setup.
    let mut action_group_refs = Vec::new();
    for action in &case.actions {
        if let Some(group) = action_server_group_ref(action) {
            action_group_refs.push(group);
        }
    }
    if !action_group_refs.is_empty() {
        match validate_action_groups(api, &action_group_refs).await {
            Ok(()) => {}
            Err(cause) => {
                perf.setup_ms += ProbeTimings::ms(section.elapsed());
                return Ok(setup_failure_result(
                    &case.name,
                    "validate action groups (G4)",
                    &cause,
                ));
            }
        }
    }

    // Concurrencia (pre-spawn): el target exige 2 permits SIMULTÁNEOS.
    if case.target.is_some() && manager.concurrency() < 2 {
        perf.setup_ms += ProbeTimings::ms(section.elapsed());
        return Ok(setup_failure_result(
            &case.name,
            "probe concurrency",
            CONCURRENCY_CAUSE,
        ));
    }

    // G4 de los grupos del TARGET (pre-spawn: jamás se conecta una probe
    // condenada; la asignación real re-verifica igual que en el actor).
    if let Some(target) = &case.target
        && let Err(cause) = check_g4(api.config(), &target.as_server_groups)
    {
        perf.setup_ms += ProbeTimings::ms(section.elapsed());
        return Ok(setup_failure_result(
            &case.name,
            "assign target groups",
            &cause.to_string(),
        ));
    }
    perf.setup_ms += ProbeTimings::ms(section.elapsed());

    // Spawn del TARGET antes del actor (sufijo garantizado distinto —
    // [`target_suffix`]). Fallo aquí = Err: aún no hay nada que limpiar.
    // El wall COMPLETO del spawn (con el bloque de conexión y sus pausas
    // dentro) es la fase `target_connect_ms` (Fase 2 del plan de rendimiento).
    let target = match &case.target {
        Some(_) => {
            let section = std::time::Instant::now();
            let spawned = manager.spawn(&target_suffix(&case.name)).await;
            perf.target_connect_ms = ProbeTimings::ms(section.elapsed());
            Some(spawned?)
        }
        None => None,
    };

    // Grupos/canal del target (mismo patrón que el actor; G4 ya pasó la
    // pre-verificación). Fallo → fila setup; la limpieza de abajo recoge al
    // target. La asignación ES setup del caso (se cronometra en ambos
    // desenlaces).
    if let (Some(cfg), Some(t)) = (case.target.as_ref(), target.as_ref()) {
        let section = std::time::Instant::now();
        if let Err((stage, cause)) =
            assign_probe_groups(api, t, &cfg.as_server_groups, cfg.as_channel_group.as_ref()).await
        {
            perf.setup_ms += ProbeTimings::ms(section.elapsed());
            let result = setup_failure_result(&case.name, stage, &cause);
            cleanup_tail(manager, api, None, target.as_ref(), None, perf).await;
            return Ok(result);
        }
        perf.setup_ms += ProbeTimings::ms(section.elapsed());
    }

    // Grupo scratch: crear con la admin (G5/G2 de la GuardedApi — el error
    // es el MISMO que vería `group_create`) y REGISTRARLO inmediatamente
    // para el cleanup/barrido. Fallo → fila setup (nada del actor que
    // limpiar; el target sí, si existía).
    let section = std::time::Instant::now();
    let scratch = match &case.scratch_group {
        Some(cfg) => match create_scratch_group(api, &case.name, cfg).await {
            Ok(sgid) => {
                if let Err(cause) = manager.track_scratch_group(sgid).await {
                    tracing::error!(
                        sgid,
                        %cause,
                        "grupo scratch quedó SIN seguir: el cleanup del caso no lo \
                         borrará y el barrido tampoco lo conoce"
                    );
                }
                Some(sgid)
            }
            Err(cause) => {
                perf.scratch_ms += ProbeTimings::ms(section.elapsed());
                let result = setup_failure_result(&case.name, "create scratch group", &cause);
                cleanup_tail(manager, api, None, target.as_ref(), None, perf).await;
                return Ok(result);
            }
        },
        None => None,
    };
    perf.scratch_ms += ProbeTimings::ms(section.elapsed());

    // Spawn del ACTOR (como hoy). Fallo real → limpiar TODO lo ya creado
    // (target + scratch) y propagar el Err: jamás queda nada sin limpiar.
    // El wall COMPLETO del spawn (con el bloque de conexión y sus pausas
    // dentro) es la fase `connect_ms`, EL sospechoso principal del plan
    // (Fase 2 del plan de rendimiento).
    let section = std::time::Instant::now();
    let probe = match manager.spawn(&scenario_suffix(&case.name)).await {
        Ok(probe) => probe,
        Err(cause) => {
            perf.connect_ms = ProbeTimings::ms(section.elapsed());
            cleanup_tail(manager, api, None, target.as_ref(), scratch, perf).await;
            return Err(cause);
        }
    };
    perf.connect_ms = ProbeTimings::ms(section.elapsed());
    perf.retries = u64::try_from(probe.connect_attempts).unwrap_or(u64::MAX);

    // Setup del actor + acciones EN SERIE + evaluación (run_spawned, 4.3).
    // El cldbid del TARGET y el sgid del scratch viajan al ctx: son los ids
    // sobre los que actúan las acciones de rangos/permisos (Fase 2).
    let result = run_spawned(
        manager,
        api,
        case,
        view,
        &probe,
        target.as_ref().map(|t| t.cldbid),
        scratch,
        perf,
    )
    .await;

    // Limpieza garantizada (éxito o fallo a cualquier paso), EN ORDEN:
    // actor probe → target probe → grupo scratch. Un fallo REAL de cleanup
    // deja la entrada en registro/archivo para sweep_orphans (4.1) y se
    // reporta: jamás se traga en silencio.
    cleanup_tail(manager, api, Some(&probe), target.as_ref(), scratch, perf).await;
    Ok(result)
}

/// Causa bilingüe de la fila setup por concurrencia insuficiente con target.
const CONCURRENCY_CAUSE: &str = "EN: profile probe_concurrency must be >= 2 for cases with a \
     target (the actor and the target probe run at the same time) / Spanish: probe_concurrency \
     del perfil debe ser >= 2 para casos con target (el actor y el target corren a la vez)";

/// Limpieza SIEMPRE del caso, EN ORDEN: actor probe → target probe → grupo
/// scratch (`servergroupdel force=1`). Jamás propaga error: cada fallo real
/// se reporta por `tracing::error!` y queda registrado para `sweep_orphans`
/// (probes y scratch — el sgid NO se da de baja si el borrado falló).
/// Cronometra su wall completo en [`ProbeTimings::cleanup_ms`] (Fase 2 del
/// plan de rendimiento; se llama UNA vez por caso).
async fn cleanup_tail<T: ServerApi + 'static>(
    manager: &ProbeManager<T>,
    api: &GuardedApi<T>,
    actor: Option<&Probe>,
    target: Option<&Probe>,
    scratch: Option<u32>,
    perf: &mut ProbeTimings,
) {
    let section = std::time::Instant::now();
    let probes = [("actor", actor), ("target", target)];
    for (role, probe) in probes
        .into_iter()
        .filter_map(|(role, probe)| probe.map(|probe| (role, probe)))
    {
        if let Err(cause) = probe.cleanup().await {
            tracing::error!(
                role,
                uid = %probe.uid,
                nickname = %probe.nickname,
                cause = %cause,
                "cleanup del probe del escenario falló; la entrada queda para \
                 sweep_orphans"
            );
        }
    }
    if let Some(sgid) = scratch {
        // force=1: el scratch se borra AUNQUE el caso haya dejado a alguien
        // dentro (las membresías mueren con el grupo — patrón `group_delete`).
        match api.delete_group(GroupKind::Server, sgid, true).await {
            Ok(()) | Err(ApiError::Server(TsError::Command { id: 4864, .. })) => {
                if let Err(cause) = manager.untrack_scratch_group(sgid).await {
                    tracing::error!(
                        sgid,
                        %cause,
                        "borrado del scratch ok pero la baja del registro falló; el \
                         barrido lo repasará (4864 = ya no existía)"
                    );
                }
            }
            Err(cause) => {
                tracing::error!(
                    sgid,
                    cause = %cause,
                    "borrado del grupo scratch falló; el sgid queda registrado para \
                     sweep_orphans"
                );
            }
        }
    }
    perf.cleanup_ms = ProbeTimings::ms(section.elapsed());
}

/// Crea el grupo scratch del caso con la admin — el MISMO camino que
/// `group_create` (5.3): con `copy_from` resuelve el origen (id o nombre)
/// y copia (`servergroupcopy`; la GuardedApi aplica G2 al origen protegido
/// y G5 al nombre nuevo), sin él `servergroupadd`. El nombre lo genera
/// [`scratch_group_name`] (conforme a G5 de antemano).
///
/// # Errors
/// Causa para la fila `(setup)` (resolución del origen incluida).
async fn create_scratch_group<T: ServerApi + 'static>(
    api: &GuardedApi<T>,
    case_name: &str,
    scratch: &ScenarioScratch,
) -> Result<u32, String> {
    let name = scratch_group_name(api.config(), case_name);
    match &scratch.copy_from {
        Some(reference) => {
            let src = GroupRef::parse(reference).map_err(|cause| cause.to_string())?;
            let sgid = resolve_group(api, GroupKind::Server, &src)
                .await
                .map_err(|cause| cause.to_string())?;
            api.copy_group(GroupKind::Server, sgid, &name, None)
                .await
                .map_err(|cause| cause.to_string())
        }
        None => api
            .create_group(GroupKind::Server, &name, None)
            .await
            .map_err(|cause| cause.to_string()),
    }
}

/// Corre VARIOS casos EN SERIE (una probe nueva por caso, cada una con
/// cleanup garantizado) y devuelve la tabla completa. Un caso cuyo spawn
/// falla entra como fila `"(setup)"` fallida (la tabla nunca pierde casos).
pub async fn run_scenario<T: ServerApi + 'static>(
    manager: &ProbeManager<T>,
    api: &GuardedApi<T>,
    cases: &[ScenarioCase],
    view: &CatalogView,
) -> Vec<ScenarioResult> {
    let mut results = Vec::with_capacity(cases.len());
    for case in cases {
        let result = match run_case(manager, api, case, view).await {
            Ok(result) => result,
            Err(cause) => setup_failure_result(&case.name, "spawn probe", &cause.to_string()),
        };
        results.push(result);
    }
    results
}

/// Asigna a UNA probe (actor o target) sus grupos de server (G4 dentro de
/// [`Probe::assign_groups`]) y su grupo de canal opcional (ruta → cid con
/// la admin, `setclientchannelgroup` por cldbid). Patrón compartido del
/// setup; `Err` = `(etapa para la fila setup, causa)`.
async fn assign_probe_groups<T: ServerApi + 'static>(
    api: &GuardedApi<T>,
    probe: &Probe,
    as_server_groups: &[u32],
    as_channel_group: Option<&(u32, String)>,
) -> Result<(), (&'static str, String)> {
    if let Err(cause) = probe.assign_groups(as_server_groups).await {
        return Err(("assign server groups", cause.to_string()));
    }
    if let Some((cgid, path)) = as_channel_group {
        let assigned = match resolve_channel(api, &ChannelRef::Path(path.clone())).await {
            Ok(cid) => {
                api.set_channel_group_of_client(*cgid, cid, probe.cldbid)
                    .await
            }
            Err(cause) => Err(ApiError::InvalidInput(format!(
                "as_channel_group path '{path}' does not resolve: {cause}"
            ))),
        };
        if let Err(cause) = assigned {
            return Err(("assign channel group", cause.to_string()));
        }
    }
    Ok(())
}

/// Cuerpo de [`run_case`] con la probe ACTOR ya en pie (todo lo que falla
/// aquí queda en el [`ScenarioResult`]; run_case limpia al salir — también
/// al target y al scratch). El TARGET ya está spawnado con sus grupos: las
/// acciones de rangos/permisos (Fase 2) actúan sobre SU cldbid y sobre el
/// sgid del scratch, que llegan aquí para el [`ActionCtx`].
/// Cronometra en [`ProbeTimings`] (Fase 2 del plan de rendimiento): la
/// asignación del actor y el ctx van a `setup_ms`; la ejecución de las
/// acciones, a `actions_ms`. Los 8 parámetros son la firma natural del
/// cuerpo del caso (mismo patrón que la tool `conn` de bot-edicion), de ahí
/// el allow de `too_many_arguments`.
#[allow(clippy::too_many_arguments)]
async fn run_spawned<T: ServerApi + 'static>(
    manager: &ProbeManager<T>,
    api: &GuardedApi<T>,
    case: &ScenarioCase,
    view: &CatalogView,
    probe: &Probe,
    target_cldbid: Option<u32>,
    scratch_sgid: Option<u32>,
    perf: &mut ProbeTimings,
) -> ScenarioResult {
    // 1) Grupos de server (G4 dentro: un protegido → ProbeError::Guard4 con
    //    mensaje explicativo → UNA fila fallida, NO un Err; el probe se
    //    limpia igual en run_case) + grupo de canal opcional. Setup del caso
    //    (se cronometra en ambos desenlaces).
    let section = std::time::Instant::now();
    if let Err((stage, cause)) = assign_probe_groups(
        api,
        probe,
        &case.as_server_groups,
        case.as_channel_group.as_ref(),
    )
    .await
    {
        perf.setup_ms += ProbeTimings::ms(section.elapsed());
        return setup_failure_result(&case.name, stage, &cause);
    }
    perf.setup_ms += ProbeTimings::ms(section.elapsed());

    // 2) ActionCtx (el caller de run_action eres TÚ: ids resueltos aquí).
    //    Lecturas de la admin (permission_list, channels, grupos, clientes):
    //    también preparación del caso → setup_ms.
    let section = std::time::Instant::now();
    let ctx = match build_ctx(manager, api, probe, target_cldbid, scratch_sgid).await {
        Ok(ctx) => ctx,
        Err(cause) => {
            perf.setup_ms += ProbeTimings::ms(section.elapsed());
            return setup_failure_result(&case.name, "build action context", &cause.to_string());
        }
    };
    perf.setup_ms += ProbeTimings::ms(section.elapsed());

    // 3) Acciones EN SERIE (la conexión del probe es serie, D8). run_action
    //    NUNCA falla: el Error del server es el veredicto. Un canal creado
    //    se sigue para el cleanup (deber documentado del caller de 4.2).
    //    El bucle COMPLETO (veredicto + seguimiento del canal creado) es la
    //    fase `actions_ms`.
    let section = std::time::Instant::now();
    let mut outcomes = Vec::with_capacity(case.actions.len());
    for action in &case.actions {
        let outcome = run_action(probe, &ProbeAction::from(action.clone()), &ctx).await;
        if let ProbeOutcome::Allowed { detail } = &outcome
            && let Some(cid) = parse_created_cid(detail)
            && let Err(cause) = manager.track_channel(&probe.uid, cid).await
        {
            tracing::error!(
                uid = %probe.uid,
                cid,
                cause = %cause,
                "canal creado por el probe quedó SIN seguir: el cleanup no lo borrará"
            );
        }
        outcomes.push(Some(outcome));
    }
    perf.actions_ms = ProbeTimings::ms(section.elapsed());

    // 4) Evaluación PURA: veredictos + expectativas → tabla.
    evaluate(case, &outcomes, view)
}

/// [`ActionCtx`] del escenario (los ids que `run_action` exige, resueltos
/// con la admin AQUÍ):
///
/// * `perm_names` desde `permission_list()` (normalizados, D6).
/// * `channel_ids` caminando el árbol de `channels()` en local
///   ([`channel_paths`]; misma semántica de rutas que `resolve`).
/// * `own_clid` desde [`ProbeManager::live_probes`] por uid (clientmove sin
///   clid DESCONECTA al probe — hallazgo live de 4.2).
/// * `own_channel` + grupos del probe desde la vista de clientes de la admin
///   (`live_probes` no lleva el canal actual; el match es por uid, jamás por
///   nickname — G4). LECTURA AUXILIAR: si falla (p. ej. `Unsupported`), se
///   sigue con `None`/0 grupos y warn — solo degrada `SendChannelMessage` y
///   los veredictos `Computed`.
/// * `probe_perm_values` (máximo entre SUS grupos, [`max_group_perm`]) para
///   el `Computed` de `RequestTalkPower`.
/// * `target_cldbid` + `scratch_sgid` (Fase 2): cldbid de la probe target y
///   sgid del grupo scratch, creados por [`run_case`].
/// * `group_ids`/`channel_group_ids` (Fase 2): listados de la admin
///   (`server_groups()`/`channel_groups()`) por nombre normalizado (D6) —
///   las acciones de rangos resuelven `group` (nombre o id) contra ellos.
///
/// # Errors
/// [`ApiError`] de las lecturas OBLIGATORIAS (`permission_list`, `channels`,
/// `server_groups`, `channel_groups`).
async fn build_ctx<T: ServerApi + 'static>(
    manager: &ProbeManager<T>,
    api: &GuardedApi<T>,
    probe: &Probe,
    target_cldbid: Option<u32>,
    scratch_sgid: Option<u32>,
) -> Result<ActionCtx, ApiError> {
    let mut perm_names = HashMap::new();
    for p in api.permission_list().await? {
        perm_names.insert(p.id, Catalog::normalize(&p.name));
    }
    let channels = api.channels().await?;
    let channel_ids = channel_paths(&channels);

    // Listados de grupos por nombre normalizado (Fase 2): materia de la
    // resolución de `group` (nombre exacto primero, fallback id numérico).
    let mut group_ids = HashMap::new();
    for g in api.server_groups().await? {
        group_ids.insert(Catalog::normalize(&g.name), g.id);
    }
    let mut channel_group_ids = HashMap::new();
    for g in api.channel_groups().await? {
        channel_group_ids.insert(Catalog::normalize(&g.name), g.id);
    }

    let own_clid = manager
        .live_probes()
        .into_iter()
        .find(|info| info.uid == probe.uid)
        .and_then(|info| info.clid);

    let (own_channel, probe_groups) = match api.clients().await {
        Ok(clients) => clients
            .iter()
            .find(|c| c.uid.as_deref() == Some(probe.uid.as_str()))
            .map(|c| (c.channel, c.server_groups.clone()))
            .unwrap_or_else(|| (None, Vec::new())),
        Err(cause) => {
            tracing::warn!(
                uid = %probe.uid,
                cause = %cause,
                "vista de clientes ilegible para el ctx del escenario: sin canal propio ni \
                 grupos del probe (degrada SendChannelMessage y los Computed)"
            );
            (None, Vec::new())
        }
    };

    let mut probe_perm_values = HashMap::new();
    for name in ["i_client_talk_power", "b_client_request_talk_power"] {
        let value = max_group_perm(api, &probe_groups, name).await.unwrap_or(0);
        probe_perm_values.insert(name.to_owned(), value);
    }

    Ok(ActionCtx {
        perm_names,
        channel_ids,
        own_channel,
        own_clid,
        probe_perm_values,
        target_cldbid,
        group_ids,
        channel_group_ids,
        scratch_sgid,
    })
}

// ------------------------------------------------- partes puras (unit) ----

/// Base común de los sufijos de nickname: `scn-<nombre saneado>` — solo
/// alfanuméricos ASCII y '-', sin `-` sobrantes en los bordes. Vacío tras
/// sanear → `scn-case`.
fn suffix_base(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        return "scn-case".to_owned();
    }
    format!("scn-{trimmed}")
}

/// Sufijo de nickname para la probe ACTOR de un caso: la base saneada
/// recortada a [`MAX_SUFFIX_CHARS`] caracteres (todo ASCII: el corte no
/// parte UTF-8).
#[must_use]
pub fn scenario_suffix(name: &str) -> String {
    let mut suffix = suffix_base(name);
    suffix.truncate(MAX_SUFFIX_CHARS);
    suffix
}

/// Sufijo de nickname para la probe TARGET de un caso: `'t'` + la base
/// recortada a [`MAX_SUFFIX_CHARS`] − 1. Los sufijos del actor SIEMPRE
/// empiezan por `scn-` y el del target por `t`: NUNCA coinciden aunque el
/// recorte iguale el resto (dos probes con el mismo nickname son
/// indistinguibles en los diagnósticos del server).
#[must_use]
pub fn target_suffix(name: &str) -> String {
    let mut suffix = String::from("t");
    suffix.extend(suffix_base(name).chars().take(MAX_SUFFIX_CHARS - 1));
    suffix
}

/// Nombre del grupo SCRATCH de un caso, conforme a G5 de antemano: con el
/// prefijo de test en modo test (`"{prefix} TESTER-{sufijo del target}"`) y
/// distinguishable fuera de él (`"TESTER-{sufijo} scratch"`).
#[must_use]
pub fn scratch_group_name(config: &GuardConfig, case_name: &str) -> String {
    let suffix = target_suffix(case_name);
    if config.test_mode {
        format!("{} TESTER-{suffix}", config.test_prefix)
    } else {
        format!("TESTER-{suffix} scratch")
    }
}

/// G5 (PURO, para [`run_case`] y la tool `probe_run` de Fase 5.6): en modo
/// test, el nombre de CADA acción `CreateChannel` del caso debe llevar el
/// prefijo de test (los canales son la única entidad que el caso CREA; las
/// rutas que cita deben existir ya y su nombre ACTUAL no se valida aquí).
/// `Err` con la descripción de la PRIMERA acción ofensora (su
/// [`action_summary`] y la regla). `run_action`/`Probe::exec` siguen CRUDOS
/// por diseño (doc de 4.2): la validación vive en el runner del escenario y
/// en la tool.
///
/// # Errors
/// Descripción de la primera `CreateChannel` cuyo nombre no lleva el prefijo.
pub fn actions_respect_test_prefix(
    config: &GuardConfig,
    actions: &[ScenarioAction],
) -> Result<(), String> {
    if !config.test_mode {
        return Ok(());
    }
    for action in actions {
        if let ScenarioAction::CreateChannel { name, .. } = action
            && !name.starts_with(&config.test_prefix)
        {
            return Err(format!(
                "{}: name '{name}' does not start with the test prefix '{}' (G5: test mode \
                 only allows creating '{} …' channels)",
                action_summary(action),
                config.test_prefix,
                config.test_prefix,
            ));
        }
    }
    Ok(())
}

/// Referencia de grupo de SERVER citada por una acción de rangos (Fase 2):
/// `AddToServerGroup`/`RemoveFromServerGroup`. Los grupos de CANAL
/// (`SetChannelGroup`) NO participan del G4: `GuardConfig` sólo protege
/// grupos de server, y un cgid que coincidiera numéricamente con un sgid
/// protegido sería un falso positivo (su resolución vive en el ctx del
/// runner, `channel_group_ids`).
#[must_use]
pub fn action_server_group_ref(action: &ScenarioAction) -> Option<&str> {
    match action {
        ScenarioAction::AddToServerGroup { group }
        | ScenarioAction::RemoveFromServerGroup { group } => Some(group.as_str()),
        _ => None,
    }
}

/// G4 de los grupos citados por las acciones de rangos (pre-spawn de
/// [`run_case`]): resuelve cada referencia (nombre contra el listado de la
/// admin, o id numérico) y rechaza si ALGUNA resuelta es un grupo protegido.
/// Una referencia que NO resuelve NO es G4 (el grupo no existe: será una
/// fila `Error` de la acción, el experimento). `Err` = causa bilingüe para
/// la fila `(setup)` "validate action groups (G4)".
async fn validate_action_groups<T: ServerApi + 'static>(
    api: &GuardedApi<T>,
    refs: &[&str],
) -> Result<(), String> {
    let groups = api.server_groups().await.map_err(|cause| {
        format!(
            "could not list server groups to check G4 for action group references: {cause} / \
             Spanish: no se pudo listar los grupos de servidor para verificar el G4 de los \
             grupos citados por las acciones"
        )
    })?;
    let by_name: HashMap<String, u32> = groups
        .iter()
        .map(|g| (Catalog::normalize(&g.name), g.id))
        .collect();
    let mut resolved = Vec::with_capacity(refs.len());
    for reference in refs {
        let key = Catalog::normalize(reference);
        if let Some(sgid) = by_name
            .get(&key)
            .copied()
            .or_else(|| reference.trim().parse().ok())
        {
            resolved.push(sgid);
        }
    }
    check_g4(api.config(), &resolved).map_err(|cause| {
        format!(
            "{cause} / Spanish: una acción de rangos concedería un grupo de servidor \
             PROTEGIDO a la probe target (G4: los probes jamás reciben grupos protegidos, \
             ni por asignación ni por acciones)"
        )
    })
}

/// Ruta completa (`Padre/Hijo`, nombres normalizados — D6) → cid, caminando
/// el árbol de `channels()` EN LOCAL (sin más lecturas). Misma semántica de
/// niveles que [`crate::resolve::resolve_channel`]: raíz = `parent` nulo o 0;
/// techo de pasos ante un árbol con ciclo (ruta parcial mejor que colgar).
#[must_use]
pub(crate) fn channel_paths(channels: &[Channel]) -> HashMap<String, u32> {
    let mut paths = HashMap::with_capacity(channels.len());
    for channel in channels {
        let mut segments: Vec<String> = Vec::new();
        let mut current = Some(channel.cid);
        let mut steps = 0usize;
        while let Some(cid) = current {
            let Some(node) = channels.iter().find(|c| c.cid == cid) else {
                break;
            };
            segments.push(Catalog::normalize(&node.name));
            steps += 1;
            if steps > channels.len() {
                break; // ciclo: dejamos la ruta parcial
            }
            current = node.parent.filter(|&p| p != 0);
        }
        segments.reverse();
        paths.insert(segments.join("/"), channel.cid);
    }
    paths
}

/// Expectativa de la acción `idx`: `All` para todas; `Per` por posición.
/// `None` = la lista `Per` es más corta que `actions` (bug del caller): la
/// fila queda `NOT RUN` y fallida en [`evaluate`].
fn expected_for(case: &ScenarioCase, idx: usize) -> Option<ExpectedOutcome> {
    match &case.expect {
        Expect::All(expected) => Some(*expected),
        Expect::Per(list) => list.get(idx).copied(),
    }
}

/// ¿El veredicto real cumple la expectativa? `Allowed`↔`Allowed`,
/// `Denied`↔`Denied`, `Any` pasa SIEMPRE; `Error` solo pasa con `Any`;
/// `Computed` cuenta como su flag `allowed` (allowed→Allowed/Deny→Denied).
fn matches_expectation(outcome: &ProbeOutcome, expected: ExpectedOutcome) -> bool {
    let as_expected = match outcome {
        ProbeOutcome::Allowed { .. } => ExpectedOutcome::Allowed,
        ProbeOutcome::Denied { .. } => ExpectedOutcome::Denied,
        ProbeOutcome::Error { .. } => return expected == ExpectedOutcome::Any,
        ProbeOutcome::Computed { allowed: true, .. } => ExpectedOutcome::Allowed,
        ProbeOutcome::Computed { allowed: false, .. } => ExpectedOutcome::Denied,
    };
    expected == ExpectedOutcome::Any || expected == as_expected
}

/// Resumen compacto EN de la acción (una línea de tabla por acción, D10).
fn action_summary(action: &ScenarioAction) -> String {
    match action {
        ScenarioAction::JoinChannel { path, password } => match password {
            Some(_) => format!("JoinChannel '{path}' (with password)"),
            None => format!("JoinChannel '{path}'"),
        },
        ScenarioAction::CreateChannel {
            name,
            parent,
            permanent,
        } => {
            let kind = if *permanent { "permanent" } else { "temporary" };
            match parent {
                Some(parent) => format!("CreateChannel '{name}' under '{parent}' ({kind})"),
                None => format!("CreateChannel '{name}' ({kind})"),
            }
        }
        ScenarioAction::EditChannel { path, topic } => match topic {
            Some(topic) => format!("EditChannel '{path}' topic='{topic}'"),
            None => format!("EditChannel '{path}'"),
        },
        ScenarioAction::DeleteChannel { path } => format!("DeleteChannel '{path}'"),
        ScenarioAction::MoveTo { path } => format!("MoveTo '{path}'"),
        ScenarioAction::SendChannelMessage { text } => format!("SendChannelMessage '{text}'"),
        ScenarioAction::RequestTalkPower => "RequestTalkPower (computed)".to_owned(),
        ScenarioAction::ListFiles { path } => format!("ListFiles '{path}'"),
        ScenarioAction::AddToServerGroup { group } => format!("AddToServerGroup '{group}'"),
        ScenarioAction::RemoveFromServerGroup { group } => {
            format!("RemoveFromServerGroup '{group}'")
        }
        ScenarioAction::SetChannelGroup { group, path } => {
            format!("SetChannelGroup '{group}' on '{path}'")
        }
        ScenarioAction::SetClientPermission { name, value } => {
            format!("SetClientPermission {name}={value}")
        }
        ScenarioAction::SetGroupPermission { name, value } => {
            format!("SetGroupPermission {name}={value} (scratch)")
        }
    }
}

/// Nombre del permiso canonizado contra el catálogo del caller (plan 4.3:
/// "permisos traducidos por catálogo"): grafía del catálogo si está,
/// normalización U+0332 si no.
fn canonical_perm(view: &CatalogView, perm: Option<&str>) -> Option<String> {
    perm.map(|name| match view.get(name) {
        Some(entry) => entry.name.clone(),
        None => Catalog::normalize(name),
    })
}

/// cid de un canal recién creado, del detalle canónico de 4.2
/// (`"channel created cid=N"`). Otros detalles → `None`.
fn parse_created_cid(detail: &str) -> Option<u32> {
    detail.strip_prefix("channel created cid=")?.parse().ok()
}

/// Resultado de setup fallido: UNA fila `"(setup)"` fallida que explica la
/// causa (G4 incluido — su mensaje nombra la regla y el sgid). Las acciones
/// del caso NO se corren (no hay filas por acción: nada se intentó).
fn setup_failure_result(case_name: &str, stage: &str, why: &str) -> ScenarioResult {
    ScenarioResult {
        case: case_name.to_owned(),
        rows: vec![ScenarioResultRow {
            action: "(setup)".to_owned(),
            expected: expected_label_en(ExpectedOutcome::Any).to_owned(),
            actual: format!("SETUP FAILED at {stage}: {why}"),
            perm: None,
            pass: false,
        }],
        pass: false,
    }
}

/// PURO: veredictos (en el MISMO orden que `case.actions`; `None` = acción
/// no corrida) + expectativas → [`ScenarioResult`]. [`run_case`] lo compone
/// con la ejecución real; los tests unitarios lo cubren entero.
fn evaluate(
    case: &ScenarioCase,
    outcomes: &[Option<ProbeOutcome>],
    view: &CatalogView,
) -> ScenarioResult {
    let mut results = Vec::with_capacity(case.actions.len());
    for (idx, action) in case.actions.iter().enumerate() {
        let summary = action_summary(action);
        let Some(expected) = expected_for(case, idx) else {
            // Lista Per más corta que actions: fila fallida que lo explica.
            results.push(ActionResult {
                action_summary: summary,
                expected: ExpectedOutcome::Any,
                actual: ProbeOutcomeDisplay {
                    verdict: "NOT_RUN".to_owned(),
                    detail: format!(
                        "NOT RUN: no expectation #{idx} (the Per list is shorter than actions)"
                    ),
                    perm: None,
                },
                pass: false,
            });
            continue;
        };
        let Some(Some(outcome)) = outcomes.get(idx) else {
            // La acción no llegó a correrse (setup abortado antes / menos
            // veredictos que acciones): fila fallida que lo dice.
            results.push(ActionResult {
                action_summary: summary,
                expected,
                actual: ProbeOutcomeDisplay {
                    verdict: "NOT_RUN".to_owned(),
                    detail: "NOT RUN (no verdict for this action)".to_owned(),
                    perm: None,
                },
                pass: false,
            });
            continue;
        };
        let display = ProbeOutcomeDisplay::from(outcome);
        results.push(ActionResult {
            action_summary: summary,
            expected,
            pass: matches_expectation(outcome, expected),
            actual: ProbeOutcomeDisplay {
                perm: canonical_perm(view, display.perm.as_deref()),
                ..display
            },
        });
    }
    to_result(&case.name, results)
}

/// Filas serializables a partir de los intermedios + veredicto global.
fn to_result(case_name: &str, results: Vec<ActionResult>) -> ScenarioResult {
    let rows: Vec<ScenarioResultRow> = results
        .iter()
        .map(|r| ScenarioResultRow {
            action: r.action_summary.clone(),
            expected: expected_label_en(r.expected).to_owned(),
            actual: r.actual.to_string(),
            perm: r.actual.perm.clone(),
            pass: r.pass,
        })
        .collect();
    let pass = !rows.is_empty() && rows.iter().all(|r| r.pass);
    ScenarioResult {
        case: case_name.to_owned(),
        rows,
        pass,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeServer;
    use crate::probe::ProbeParams;
    use crate::probe::manager::BoxFut;
    use crate::probe::state::test_util::TempDir;
    use bed_conn::connection::BedConnection;
    use std::sync::Arc;

    // ---- Helpers ----

    fn denied(perm: Option<&str>) -> ProbeOutcome {
        ProbeOutcome::Denied {
            perm: perm.map(str::to_owned),
            id: 2568,
            msg: "insufficient client permissions".to_owned(),
        }
    }

    fn allowed(detail: &str) -> ProbeOutcome {
        ProbeOutcome::Allowed {
            detail: detail.to_owned(),
        }
    }

    fn errored() -> ProbeOutcome {
        ProbeOutcome::Error {
            id: 768,
            msg: "command error (id 768): invalid channelID".to_owned(),
        }
    }

    fn computed(is_allowed: bool) -> ProbeOutcome {
        ProbeOutcome::Computed {
            allowed: is_allowed,
            detail: "talk power 0 vs needed 0 in cid 1".to_owned(),
        }
    }

    fn join(path: &str) -> ScenarioAction {
        ScenarioAction::JoinChannel {
            path: path.to_owned(),
            password: None,
        }
    }

    fn create(name: &str) -> ScenarioAction {
        ScenarioAction::CreateChannel {
            name: name.to_owned(),
            parent: None,
            permanent: false,
        }
    }

    /// Caso de dos acciones (join + create) con expectativa reemplazable.
    fn case_with(expect: Expect) -> ScenarioCase {
        ScenarioCase {
            name: "vip".to_owned(),
            as_server_groups: vec![12],
            as_channel_group: None,
            target: None,
            scratch_group: None,
            actions: vec![join("restricted"), create("[mcp-test] x")],
            expect,
        }
    }

    // ---- matching de expectativas (All / Per / Any / mismatch) ----

    #[test]
    fn all_coincidente_pasa_y_denied_trae_el_permiso() {
        let case = case_with(Expect::All(ExpectedOutcome::Denied));
        let outcomes = vec![
            Some(denied(Some("i_channel_join_power"))),
            Some(denied(Some("i_channel_max_depth"))),
        ];
        let result = evaluate(&case, &outcomes, &CatalogView::default());
        assert!(result.pass, "{}", result.render_table());
        assert_eq!(result.rows[0].perm.as_deref(), Some("i_channel_join_power"));
        assert_eq!(result.rows[0].expected, "DENIED");
        assert!(result.rows[0].actual.contains("DENIED"));
    }

    #[test]
    fn all_distinto_falla_y_la_tabla_lo_muestra() {
        let case = case_with(Expect::All(ExpectedOutcome::Denied));
        let outcomes = vec![
            Some(denied(Some("i_channel_join_power"))),
            Some(allowed("joined cid=4")),
        ];
        let result = evaluate(&case, &outcomes, &CatalogView::default());
        assert!(!result.pass);
        assert!(result.rows[0].pass);
        assert!(!result.rows[1].pass, "Allowed no cumple Denied");
        assert!(result.render_table().contains("FAIL"));
    }

    #[test]
    fn any_acepta_incluso_error_y_computed() {
        let case = case_with(Expect::All(ExpectedOutcome::Any));
        let outcomes = vec![Some(errored()), Some(computed(false))];
        let result = evaluate(&case, &outcomes, &CatalogView::default());
        assert!(result.pass, "{}", result.render_table());
    }

    #[test]
    fn per_mixto_verifica_cada_accion_por_su_expectativa() {
        let case = case_with(Expect::Per(vec![
            ExpectedOutcome::Denied,
            ExpectedOutcome::Allowed,
        ]));
        let ok = vec![
            Some(denied(Some("i_channel_join_power"))),
            Some(allowed("channel created cid=9")),
        ];
        let result = evaluate(&case, &ok, &CatalogView::default());
        assert!(result.pass, "{}", result.render_table());

        // Mismo caso, realidad invertida: la 1ª era Allowed → FAIL.
        let bad = vec![
            Some(allowed("joined cid=4")),
            Some(allowed("channel created cid=9")),
        ];
        let result = evaluate(&case, &bad, &CatalogView::default());
        assert!(!result.pass);
        assert!(!result.rows[0].pass);
        assert!(result.rows[1].pass);
    }

    #[test]
    fn per_mas_corta_deja_la_fila_extra_not_run_y_fallida() {
        let case = case_with(Expect::Per(vec![ExpectedOutcome::Denied]));
        let outcomes = vec![
            Some(denied(Some("i_channel_join_power"))),
            Some(allowed("channel created cid=9")),
        ];
        let result = evaluate(&case, &outcomes, &CatalogView::default());
        assert!(!result.pass);
        assert!(result.rows[0].pass);
        assert!(
            result.rows[1].actual.contains("NOT RUN"),
            "{}",
            result.rows[1].actual
        );
        assert!(
            result.rows[1].actual.contains("Per list is shorter"),
            "{}",
            result.rows[1].actual
        );
        assert!(!result.rows[1].pass);
    }

    #[test]
    fn veredictos_faltantes_son_not_run_fallidos() {
        let case = case_with(Expect::All(ExpectedOutcome::Denied));
        let outcomes = vec![Some(denied(Some("i_channel_join_power")))];
        let result = evaluate(&case, &outcomes, &CatalogView::default());
        assert!(!result.pass);
        assert_eq!(result.rows.len(), 2);
        assert!(result.rows[1].actual.contains("NOT RUN"));
    }

    #[test]
    fn computed_cuenta_como_su_flag_allowed() {
        let allowed_case = case_with(Expect::All(ExpectedOutcome::Allowed));
        let denied_case = case_with(Expect::All(ExpectedOutcome::Denied));
        let outcomes = vec![Some(computed(true)), Some(errored())];
        // Solo la 1ª fila importa aquí (la 2ª es Error vs Allowed → FAIL en
        // ambos): se evalúa fila por fila.
        let r_allowed = evaluate(&allowed_case, &outcomes, &CatalogView::default());
        let r_denied = evaluate(&denied_case, &outcomes, &CatalogView::default());
        assert!(r_allowed.rows[0].pass, "Computed allowed cumple Allowed");
        assert!(!r_denied.rows[0].pass, "Computed allowed NO cumple Denied");

        let outcomes = vec![Some(computed(false)), Some(errored())];
        let r_denied = evaluate(&denied_case, &outcomes, &CatalogView::default());
        assert!(r_denied.rows[0].pass, "Computed denied cumple Denied");
        let r_allowed = evaluate(&allowed_case, &outcomes, &CatalogView::default());
        assert!(!r_allowed.rows[0].pass, "Computed denied NO cumple Allowed");
    }

    #[test]
    fn caso_sin_acciones_no_pasa() {
        let mut case = case_with(Expect::All(ExpectedOutcome::Any));
        case.actions.clear();
        let result = evaluate(&case, &[], &CatalogView::default());
        assert!(!result.pass, "un caso que no verifica nada no 'pasa'");
        assert!(result.rows.is_empty());
    }

    // ---- serialización (entrada de probe_run en Fase 5) ----

    #[test]
    fn caso_serde_roundtrip_con_todos_los_campos() {
        let case = ScenarioCase {
            name: "vip".to_owned(),
            as_server_groups: vec![12, 15],
            as_channel_group: Some((6, "[mcp-test] scn-restricted".to_owned())),
            target: Some(ScenarioTarget {
                as_server_groups: vec![16],
                as_channel_group: Some((7, "[mcp-test] scn-restricted".to_owned())),
            }),
            scratch_group: Some(ScenarioScratch {
                copy_from: Some("12".to_owned()),
            }),
            actions: vec![
                join("restricted"),
                ScenarioAction::JoinChannel {
                    path: "con tra / ve".to_owned(),
                    password: Some("secret".to_owned()),
                },
                create("[mcp-test] x"),
                ScenarioAction::EditChannel {
                    path: "x".to_owned(),
                    topic: Some("tema".to_owned()),
                },
                ScenarioAction::DeleteChannel {
                    path: "x".to_owned(),
                },
                ScenarioAction::MoveTo {
                    path: "y".to_owned(),
                },
                ScenarioAction::SendChannelMessage {
                    text: "hola".to_owned(),
                },
                ScenarioAction::RequestTalkPower,
                ScenarioAction::ListFiles {
                    path: "z".to_owned(),
                },
            ],
            expect: Expect::Per(vec![
                ExpectedOutcome::Denied,
                ExpectedOutcome::Allowed,
                ExpectedOutcome::Any,
                ExpectedOutcome::Allowed,
                ExpectedOutcome::Allowed,
                ExpectedOutcome::Allowed,
                ExpectedOutcome::Any,
                ExpectedOutcome::Denied,
                ExpectedOutcome::Any,
            ]),
        };
        let v = serde_json::to_value(&case).expect("serialize");
        assert_eq!(v["name"], "vip");
        assert_eq!(v["as_server_groups"][0], 12);
        assert_eq!(v["as_channel_group"][0], 6);
        assert_eq!(v["target"]["as_server_groups"][0], 16, "target serializa");
        assert_eq!(v["scratch_group"]["copy_from"], "12", "scratch serializa");
        assert_eq!(v["expect"][1], "allowed", "ExpectedOutcome es lowercase");
        let back: ScenarioCase = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back, case);

        // Retrocompatible: un caso SIN target/scratch (JSON de antes de la
        // Fase 1) deserializa con None/None y vuelve SIN esas secciones.
        let viejo = serde_json::json!({
            "name": "old",
            "as_server_groups": [],
            "actions": ["RequestTalkPower"],
            "expect": "any",
        });
        let back: ScenarioCase = serde_json::from_value(viejo).expect("esquema viejo");
        assert_eq!(back.target, None);
        assert_eq!(back.scratch_group, None);
        let v = serde_json::to_value(&back).expect("serialize");
        assert!(
            v.get("target").is_none() && v.get("scratch_group").is_none(),
            "None se omite del JSON (skip_serializing_if): {v}"
        );

        // Expect::All serializa como un string plano (untagged).
        let all = case_with(Expect::All(ExpectedOutcome::Denied));
        let v = serde_json::to_value(&all).expect("serialize");
        assert_eq!(v["expect"], "denied");
        let back: ScenarioCase = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back.expect, Expect::All(ExpectedOutcome::Denied));
    }

    #[test]
    fn fila_y_resultado_serde_roundtrip() {
        let case = case_with(Expect::All(ExpectedOutcome::Denied));
        let outcomes = vec![
            Some(denied(Some("i_channel_join_power"))),
            Some(allowed("joined")),
        ];
        let result = evaluate(&case, &outcomes, &CatalogView::default());
        let v = serde_json::to_value(&result).expect("serialize");
        assert_eq!(v["case"], "vip");
        assert_eq!(v["rows"][0]["perm"], "i_channel_join_power");
        assert_eq!(v["rows"][0]["expected"], "DENIED");
        assert_eq!(v["pass"], serde_json::Value::Bool(false));
        let back: ScenarioResult = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back, result);
    }

    // ---- render bilingüe ----

    fn resultado_denied_con_perm() -> ScenarioResult {
        let case = case_with(Expect::All(ExpectedOutcome::Denied));
        let outcomes = vec![
            Some(denied(Some("i_channel_join_power"))),
            Some(allowed("joined cid=4")),
        ];
        evaluate(&case, &outcomes, &CatalogView::default())
    }

    #[test]
    fn tabla_en_trae_caso_accion_pass_y_permiso() {
        let result = resultado_denied_con_perm();
        let table = result.render_table();
        assert!(table.contains("case 'vip'"), "got: {table}");
        assert!(table.contains("JoinChannel 'restricted'"), "got: {table}");
        assert!(table.contains("expected DENIED"), "got: {table}");
        assert!(
            table.contains("DENIED (i_channel_join_power)"),
            "got: {table}"
        );
        assert!(
            table.contains("PASS\n") || table.contains("PASS "),
            "got: {table}"
        );
        assert!(table.contains("FAIL"), "got: {table}");
        assert!(
            table.contains("SUMMARY: case 'vip' — FAIL (1/2 actions)"),
            "got: {table}"
        );
        // Dos líneas de fila + resumen.
        assert_eq!(table.lines().count(), 3);
    }

    #[test]
    fn tabla_es_cambia_las_etiquetas() {
        let result = resultado_denied_con_perm();
        let table = result.render_table_es();
        assert!(table.contains("caso 'vip'"), "got: {table}");
        assert!(
            table.contains("acción JoinChannel 'restricted'"),
            "got: {table}"
        );
        assert!(table.contains("esperado DENEGADO"), "got: {table}");
        assert!(table.contains("FALLA"), "got: {table}");
        assert!(table.contains("OK"), "got: {table}");
        assert!(
            table.contains("RESUMEN: caso 'vip' — FALLA (1/2 acciones)"),
            "got: {table}"
        );

        // Un caso que pasa entero: etiquetas OK + PERMITIDO.
        let case = case_with(Expect::All(ExpectedOutcome::Allowed));
        let outcomes = vec![
            Some(allowed("joined cid=4")),
            Some(allowed("channel created cid=9")),
        ];
        let table = evaluate(&case, &outcomes, &CatalogView::default()).render_table_es();
        assert!(table.contains("esperado PERMITIDO"), "got: {table}");
        assert!(
            table.contains("RESUMEN: caso 'vip' — OK (2/2 acciones)"),
            "got: {table}"
        );
    }

    // ---- superficie G4 (la parte pura; la composición con cleanup es live) ----

    #[test]
    fn g4_queda_como_una_sola_fila_fallida_explicada() {
        let case = case_with(Expect::All(ExpectedOutcome::Allowed));
        let err = ProbeError::Guard4 { sgid: 9 };
        let result = setup_failure_result(&case.name, "assign server groups", &err.to_string());
        assert_eq!(
            result.rows.len(),
            1,
            "UNA fila, sin filas por acción: {result:?}"
        );
        assert!(!result.pass);
        assert_eq!(result.case, "vip");
        let row = &result.rows[0];
        assert_eq!(row.action, "(setup)");
        assert!(row.actual.contains("G4"), "nombra la regla: {}", row.actual);
        assert!(row.actual.contains("protected"), "{}", row.actual);
        assert!(row.actual.contains("9"), "nombra el sgid: {}", row.actual);
        // Serializa (la tabla también viaja por JSON en Fase 5).
        assert!(serde_json::to_string(&result).is_ok());
    }

    // ---- superficie G5 (helper pura + wiring de run_case ANTES del spawn) ----

    #[test]
    fn g5_helper_bloquea_los_nombres_sin_prefijo_en_modo_test() {
        let config = GuardConfig {
            test_mode: true,
            ..GuardConfig::default()
        };

        // Sin prefijo → Err con la descripción de la acción y la regla.
        let err = actions_respect_test_prefix(&config, &[join("restricted"), create("plain")])
            .expect_err("unprefixed create");
        assert!(err.contains("plain"), "nombra al ofensor: {err}");
        assert!(
            err.contains("CreateChannel"),
            "usa la descripción de la acción: {err}"
        );
        assert!(
            err.contains("[mcp-test]") && err.contains("G5"),
            "explica la regla: {err}"
        );

        // El PRIMER ofensor manda.
        let err = actions_respect_test_prefix(&config, &[create("a"), create("b")])
            .expect_err("first offender");
        assert!(err.contains("'a'"), "la primera acción: {err}");

        // Con prefijo → Ok; sin acciones → Ok.
        assert!(actions_respect_test_prefix(&config, &[create("[mcp-test] x")]).is_ok());
        assert!(actions_respect_test_prefix(&config, &[]).is_ok());

        // Fuera de modo test no se exige nada.
        let off = GuardConfig::default();
        assert!(actions_respect_test_prefix(&off, &[create("plain")]).is_ok());
    }

    /// `run_case` valida el G5 ANTES de spawnear: un caso con un
    /// `CreateChannel` sin prefijo en modo test entra como UNA fila
    /// `"(setup)"` fallida y NO conecta ninguna probe (el libro contable
    /// queda vacío: el run volvió antes de cualquier conexión — por eso el
    /// test puede correr contra el fake con la fábrica real intacta).
    #[tokio::test]
    async fn g5_run_case_rechaza_antes_del_spawn_con_una_sola_fila() {
        let dir = TempDir::new("scenario-g5");
        let admin = Arc::new(GuardedApi::new(
            FakeServer::new(),
            GuardConfig {
                protected_server_groups: vec![9],
                editor_cldbid: 1,
                test_mode: true,
                ..GuardConfig::default()
            },
        ));
        let mut params = ProbeParams::new("teaspeak:9987", "Bot Edicion");
        params.state_path = dir.path().join("probes_state.json");
        let manager = ProbeManager::new(admin.clone(), params);

        let case = ScenarioCase {
            name: "g5".to_owned(),
            as_server_groups: vec![12],
            as_channel_group: None,
            target: None,
            scratch_group: None,
            actions: vec![join("restricted"), create("plain")],
            expect: Expect::All(ExpectedOutcome::Any),
        };
        let result = run_case(&manager, &admin, &case, &CatalogView::default())
            .await
            .expect("el fallo de setup es una fila, NO un Err");
        assert!(!result.pass);
        assert_eq!(result.rows.len(), 1, "UNA fila, sin filas por acción");
        assert_eq!(result.rows[0].action, "(setup)");
        assert!(
            result.rows[0].actual.contains("G5") && result.rows[0].actual.contains("plain"),
            "{}",
            result.rows[0].actual
        );
        // Sin probe registrada: nada se conectó.
        assert!(manager.live_probes().is_empty());
    }

    // ---- target + scratch group (Fase 1): pre-vuelos y caminos offline ----

    /// Fábrica que falla AL INSTANTE (sin red ni reintentos): ejercita
    /// offline los caminos del runner que necesitan un spawn fallido rápido.
    struct FailingFactory;

    impl crate::probe::manager::ProbeConnFactory for FailingFactory {
        fn connect(&self, _nickname: &str) -> BoxFut<'_, Result<(BedConnection, usize), String>> {
            Box::pin(async { Err("factory de test: sin conexiones".to_owned()) })
        }
    }

    /// Gestor offline (fábrica que falla al instante) con la concurrencia
    /// pedida.
    fn manager_failing<T: ServerApi + 'static>(
        admin: Arc<GuardedApi<T>>,
        dir: &TempDir,
        concurrency: u32,
    ) -> ProbeManager<T> {
        let mut params = ProbeParams::new("teaspeak:9987", "Bot Edicion");
        params.state_path = dir.path().join("probes_state.json");
        params.concurrency = concurrency;
        ProbeManager::with_factory(admin, params, Arc::new(FailingFactory))
    }

    fn case_with_target(name: &str, target_groups: Vec<u32>) -> ScenarioCase {
        ScenarioCase {
            name: name.to_owned(),
            as_server_groups: vec![],
            as_channel_group: None,
            target: Some(ScenarioTarget {
                as_server_groups: target_groups,
                as_channel_group: None,
            }),
            scratch_group: None,
            actions: vec![],
            expect: Expect::All(ExpectedOutcome::Any),
        }
    }

    /// Concurrencia < 2 con target → UNA fila `(setup)` fallida ANTES de
    /// spawnear NADA (actor y target viven simultáneos: piden 2 permits).
    #[tokio::test]
    async fn concurrencia_menor_que_2_con_target_es_una_fila_setup() {
        let dir = TempDir::new("scenario-concurrency");
        let admin = Arc::new(GuardedApi::new(
            FakeServer::new(),
            GuardConfig {
                editor_cldbid: 1,
                ..GuardConfig::default()
            },
        ));
        let manager = manager_failing(admin.clone(), &dir, 1);

        let case = case_with_target("dual", vec![]);
        let result = run_case(&manager, &admin, &case, &CatalogView::default())
            .await
            .expect("el fallo de setup es una fila, NO un Err");
        assert!(!result.pass);
        assert_eq!(result.rows.len(), 1, "UNA fila: {result:?}");
        assert_eq!(result.rows[0].action, "(setup)");
        assert!(
            result.rows[0].actual.contains("probe_concurrency")
                && result.rows[0].actual.contains(">= 2")
                && result.rows[0].actual.contains("debe ser >= 2"),
            "bilingüe claro: {}",
            result.rows[0].actual
        );
        assert!(manager.live_probes().is_empty(), "nada se conectó");
        assert!(
            crate::probe::state::load_state(&dir.path().join("probes_state.json"))
                .expect("load")
                .is_empty(),
            "nada registrado"
        );
    }

    /// G4 en los grupos del TARGET → UNA fila `(setup)` fallida ANTES de
    /// conectar la probe condenada (misma regla que el actor).
    #[tokio::test]
    async fn g4_en_los_grupos_del_target_es_una_fila_setup() {
        let dir = TempDir::new("scenario-g4-target");
        let admin = Arc::new(GuardedApi::new(
            FakeServer::new(),
            GuardConfig {
                protected_server_groups: vec![9],
                editor_cldbid: 1,
                ..GuardConfig::default()
            },
        ));
        let manager = manager_failing(admin.clone(), &dir, 4);

        let case = case_with_target("sa-target", vec![9]);
        let result = run_case(&manager, &admin, &case, &CatalogView::default())
            .await
            .expect("el fallo de setup es una fila, NO un Err");
        assert!(!result.pass);
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0].action, "(setup)");
        assert!(
            result.rows[0].actual.contains("G4") && result.rows[0].actual.contains('9'),
            "nombra la regla y el sgid: {}",
            result.rows[0].actual
        );
        assert!(manager.live_probes().is_empty(), "nada se conectó");
        assert!(
            crate::probe::state::load_state(&dir.path().join("probes_state.json"))
                .expect("load")
                .is_empty()
        );
    }

    /// G2 en `copy_from` protegido (Server Admin) → UNA fila `(setup)`
    /// fallida que cita la regla y el sgid, y NINGÚN grupo creado (el mismo
    /// error que vería la tool `group_create`).
    #[tokio::test]
    async fn g2_en_copy_from_protegido_es_una_fila_setup() {
        let dir = TempDir::new("scenario-g2-scratch");
        let server = FakeServer::new();
        let admin = Arc::new(GuardedApi::new(
            server.clone(),
            GuardConfig {
                protected_server_groups: vec![9],
                editor_cldbid: 1,
                ..GuardConfig::default()
            },
        ));
        let manager = manager_failing(admin.clone(), &dir, 4);

        let case = ScenarioCase {
            name: "clone-sa".to_owned(),
            as_server_groups: vec![],
            as_channel_group: None,
            target: None,
            scratch_group: Some(ScenarioScratch {
                copy_from: Some("9".to_owned()),
            }),
            actions: vec![],
            expect: Expect::All(ExpectedOutcome::Any),
        };
        let result = run_case(&manager, &admin, &case, &CatalogView::default())
            .await
            .expect("el fallo de setup es una fila, NO un Err");
        assert!(!result.pass);
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0].action, "(setup)");
        assert!(
            result.rows[0].actual.contains("G2") && result.rows[0].actual.contains('9'),
            "cita G2 y el sgid: {}",
            result.rows[0].actual
        );
        // NINGÚN grupo scratch creado (el fake sigue con sus 10 de always).
        assert_eq!(
            server.server_groups().await.expect("grupos").len(),
            FakeServer::new()
                .server_groups()
                .await
                .expect("grupos")
                .len(),
        );
        assert!(manager.tracked_scratch_groups().is_empty());
    }

    /// Scratch creado y borrado TAMBIÉN en el camino de error: con la
    /// fábrica que falla al instante, el caso con scratch llega al spawn del
    /// actor (el scratch SE creó — si no, habría fila setup), falla ahí y la
    /// limpieza borra el grupo y lo da de baja. `Err` ⇔ nada sin limpiar.
    #[tokio::test]
    async fn scratch_se_crea_y_se_borra_incluso_cuando_el_spawn_falla() {
        let dir = TempDir::new("scenario-scratch-cleanup");
        let server = FakeServer::new();
        let admin = Arc::new(GuardedApi::new(
            server.clone(),
            GuardConfig {
                editor_cldbid: 1,
                ..GuardConfig::default()
            },
        ));
        let manager = manager_failing(admin.clone(), &dir, 4);

        let case = ScenarioCase {
            name: "scratchy".to_owned(),
            as_server_groups: vec![],
            as_channel_group: None,
            target: None,
            scratch_group: Some(ScenarioScratch { copy_from: None }),
            actions: vec![],
            expect: Expect::All(ExpectedOutcome::Any),
        };
        let cause = run_case(&manager, &admin, &case, &CatalogView::default())
            .await
            .expect_err("el spawn del actor falla (fábrica offline)");
        assert!(
            matches!(cause, ProbeError::Connect(_)),
            "fallo REAL de spawn (no de setup): {cause:?}"
        );

        // El scratch SE creó (llegamos al spawn del actor) y la limpieza lo
        // borró: no queda el grupo ni el registro.
        let name = scratch_group_name(admin.config(), "scratchy");
        assert!(
            server
                .server_groups()
                .await
                .expect("grupos")
                .iter()
                .all(|g| g.name != name),
            "el scratch '{name}' fue borrado por el cleanup"
        );
        assert!(manager.tracked_scratch_groups().is_empty());
        assert!(manager.live_probes().is_empty());
        assert!(
            crate::probe::state::load_state(&dir.path().join("probes_state.json"))
                .expect("load")
                .is_empty()
        );
    }

    /// El spawn del TARGET que falla es un `Err` REAL (run_scenario lo
    /// convierte en su fila "(setup)"), sin fila intermedia y sin nada
    /// creado (todavía no había scratch ni actor).
    #[tokio::test]
    async fn spawn_del_target_que_falla_no_deja_nada() {
        let dir = TempDir::new("scenario-target-spawn-fail");
        let server = FakeServer::new();
        let admin = Arc::new(GuardedApi::new(
            server.clone(),
            GuardConfig {
                editor_cldbid: 1,
                ..GuardConfig::default()
            },
        ));
        let manager = manager_failing(admin.clone(), &dir, 4);

        let mut case = case_with_target("t-fail", vec![]);
        case.scratch_group = Some(ScenarioScratch { copy_from: None });
        let cause = run_case(&manager, &admin, &case, &CatalogView::default())
            .await
            .expect_err("el spawn del TARGET falla primero");
        assert!(matches!(cause, ProbeError::Connect(_)), "{cause:?}");
        // Nada creado: el scratch va DESPUÉS del spawn del target.
        assert!(
            server
                .server_groups()
                .await
                .expect("grupos")
                .iter()
                .all(|g| !g.name.contains("TESTER-")),
            "sin grupos scratch"
        );
        assert!(manager.tracked_scratch_groups().is_empty());
        assert!(manager.live_probes().is_empty());
    }

    // ---- sufijo de nickname ----

    #[test]
    fn sufijo_saneado_para_el_nickname() {
        assert_eq!(scenario_suffix("guest"), "scn-guest");
        assert_eq!(scenario_suffix("vip"), "scn-vip");
        // Caracteres fuera de [a-zA-Z0-9-] fuera; '-' de bordes recortados.
        assert_eq!(scenario_suffix("¡Hola ñ_1!"), "scn-Hola1");
        assert_eq!(scenario_suffix("--odd--"), "scn-odd");
        // Vacío tras sanear → centinela.
        assert_eq!(scenario_suffix("¡ñ!"), "scn-case");
        assert_eq!(scenario_suffix(""), "scn-case");
        // Recorte a 12 caracteres TOTALES (todo ASCII: corte por bytes ok).
        let long = scenario_suffix("un-nombre-muy-largo");
        assert_eq!(long.chars().count(), 12, "got: {long}");
        assert!(long.starts_with("scn-"), "got: {long}");
    }

    /// Sufijo del TARGET: SIEMPRE distinto del del actor — empieza por `t`
    /// mientras el del actor empieza por `scn-` — aunque el recorte de
    /// MAX_SUFFIX_CHARS iguale el resto (dos probes con el mismo nickname
    /// serían indistinguibles en el server).
    #[test]
    fn sufijo_del_target_nunca_coincide_con_el_del_actor() {
        assert_eq!(target_suffix("vip"), "tscn-vip");
        assert_eq!(target_suffix(""), "tscn-case");
        // Nombre largo: ambos recortados, pero distinto prefijo inicial.
        let long = "abcdefgtzzzzzzzz";
        assert_ne!(
            target_suffix(long),
            scenario_suffix(long),
            "el recorte no debe igualarlos: {} vs {}",
            target_suffix(long),
            scenario_suffix(long)
        );
        assert!(target_suffix(long).starts_with('t'));
        assert!(scenario_suffix(long).starts_with("scn-"));
        assert_eq!(target_suffix(long).chars().count(), MAX_SUFFIX_CHARS);
    }

    /// Nombre del grupo scratch: prefijo de test en modo test (G5 se cumple
    /// de antemano) y sufijo distinguishable fuera de él.
    #[test]
    fn nombre_del_scratch_respeta_el_modo_test() {
        let on = GuardConfig {
            test_mode: true,
            ..GuardConfig::default()
        };
        assert_eq!(
            scratch_group_name(&on, "vip"),
            "[mcp-test] TESTER-tscn-vip",
            "con prefijo en modo test"
        );
        let off = GuardConfig::default();
        assert_eq!(
            scratch_group_name(&off, "vip"),
            "TESTER-tscn-vip scratch",
            "distinguishable fuera de test"
        );
    }

    /// La fila `(setup)` nueva (concurrencia con target) renderiza EN y ES
    /// sin romper la tabla bilingüe.
    #[test]
    fn fila_setup_de_concurrencia_renderiza_en_es() {
        let case = ScenarioCase {
            target: Some(ScenarioTarget {
                as_server_groups: vec![],
                as_channel_group: None,
            }),
            ..case_with(Expect::All(ExpectedOutcome::Any))
        };
        let result = setup_failure_result(&case.name, "probe concurrency", CONCURRENCY_CAUSE);
        let en = result.render_table();
        assert!(en.contains("(setup)"), "got: {en}");
        assert!(en.contains("probe_concurrency"), "EN bilingüe: {en}");
        assert!(en.contains("must be >= 2"), "EN: {en}");
        assert!(en.contains("Spanish:"), "trae el ES: {en}");
        assert!(en.contains("FAIL"));
        let es = result.render_table_es();
        assert!(es.contains("caso 'vip'"), "ES: {es}");
        assert!(es.contains("(setup)"), "la acción queda EN: {es}");
        assert!(es.contains("FALLA"));
    }

    // ---- caminata de rutas de canal ----

    fn ch(cid: u32, parent: Option<u32>, name: &str) -> Channel {
        Channel {
            cid,
            parent,
            order: None,
            name: name.to_owned(),
            props: crate::model::ChannelProps::default(),
        }
    }

    #[test]
    fn rutas_de_canal_caminan_el_arbol_en_local() {
        // raíz: 1 "Default" (parent Some(0), forma del cable) · 10 "Lobby"
        // 10 ── 20 "Sub"; 30 con U+0332 (grafía ts3 → normalizada).
        let channels = vec![
            ch(1, Some(0), "Default"),
            ch(10, None, "Lobby"),
            ch(20, Some(10), "Sub"),
            ch(30, None, "Lobby\u{0332}2"),
        ];
        let paths = channel_paths(&channels);
        assert_eq!(paths.get("Default"), Some(&1));
        assert_eq!(paths.get("Lobby"), Some(&10));
        assert_eq!(paths.get("Lobby/Sub"), Some(&20));
        assert_eq!(
            paths.get("Lobby2"),
            Some(&30),
            "U+0332 normalizado igual que resolve"
        );
        assert!(
            !paths.contains_key("Sub"),
            "los hijos van por ruta completa"
        );
    }

    #[test]
    fn arbol_con_ciclo_no_cuelga_la_caminata() {
        // (defensivo: la admin no manda ciclos, pero el techo evita colgar)
        let channels = vec![ch(1, Some(2), "A"), ch(2, Some(1), "B")];
        let paths = channel_paths(&channels);
        assert_eq!(paths.len(), 2, "rutas parciales, sin pánico: {paths:?}");
    }

    // ---- piezas chicas ----

    #[test]
    fn cid_del_canal_creado_se_parsea_del_detalle() {
        assert_eq!(parse_created_cid("channel created cid=12"), Some(12));
        assert_eq!(parse_created_cid("joined cid=4"), None);
        assert_eq!(parse_created_cid("channel created cid=abc"), None);
    }

    #[test]
    fn perm_canonizado_contra_el_catalogo() {
        let view = CatalogView::merge(Catalog::embedded(), &[]);
        assert_eq!(
            canonical_perm(&view, Some("i_channel_max_depth")).as_deref(),
            Some("i_channel_max_depth"),
            "grafía del catálogo"
        );
        assert_eq!(
            canonical_perm(&view, Some("fantasma\u{0332}x")).as_deref(),
            Some("fantasmax"),
            "sin entrada en el catálogo → solo normalización U+0332"
        );
        assert_eq!(canonical_perm(&view, None), None);
    }

    #[test]
    fn espejo_scenario_action_convierte_1_a_1() {
        // El espejo cubre TODAS las variantes de ProbeAction (mismas formas).
        let pairs = [
            (
                ScenarioAction::JoinChannel {
                    path: "a".to_owned(),
                    password: Some("p".to_owned()),
                },
                ProbeAction::JoinChannel {
                    path: "a".to_owned(),
                    password: Some("p".to_owned()),
                },
            ),
            (
                ScenarioAction::CreateChannel {
                    name: "[mcp-test] x".to_owned(),
                    parent: Some("p".to_owned()),
                    permanent: true,
                },
                ProbeAction::CreateChannel {
                    name: "[mcp-test] x".to_owned(),
                    parent: Some("p".to_owned()),
                    permanent: true,
                },
            ),
            (
                ScenarioAction::EditChannel {
                    path: "a".to_owned(),
                    topic: None,
                },
                ProbeAction::EditChannel {
                    path: "a".to_owned(),
                    topic: None,
                },
            ),
            (
                ScenarioAction::DeleteChannel {
                    path: "a".to_owned(),
                },
                ProbeAction::DeleteChannel {
                    path: "a".to_owned(),
                },
            ),
            (
                ScenarioAction::MoveTo {
                    path: "a".to_owned(),
                },
                ProbeAction::MoveTo {
                    path: "a".to_owned(),
                },
            ),
            (
                ScenarioAction::SendChannelMessage {
                    text: "t".to_owned(),
                },
                ProbeAction::SendChannelMessage {
                    text: "t".to_owned(),
                },
            ),
            (
                ScenarioAction::RequestTalkPower,
                ProbeAction::RequestTalkPower,
            ),
            (
                ScenarioAction::ListFiles {
                    path: "a".to_owned(),
                },
                ProbeAction::ListFiles {
                    path: "a".to_owned(),
                },
            ),
        ];
        for (scenario, probe) in pairs {
            assert_eq!(ProbeAction::from(scenario), probe);
        }
    }

    // ---- Fase 2: acciones de rangos/permisos sobre target/scratch ----

    /// Referencias de grupo de server para el G4: sólo las acciones de
    /// rangos de server las traen (SetChannelGroup queda fuera — G4 sólo
    /// protege grupos de server, ver la doc del helper).
    #[test]
    fn helper_action_server_group_ref_solo_rangos() {
        let add = ScenarioAction::AddToServerGroup {
            group: "Miembros".to_owned(),
        };
        let del = ScenarioAction::RemoveFromServerGroup {
            group: "12".to_owned(),
        };
        let chgrp = ScenarioAction::SetChannelGroup {
            group: "Nuevo".to_owned(),
            path: "Lobby".to_owned(),
        };
        let perm = ScenarioAction::SetClientPermission {
            name: "i_client_talk_power".to_owned(),
            value: 40,
        };
        assert_eq!(action_server_group_ref(&add), Some("Miembros"));
        assert_eq!(action_server_group_ref(&del), Some("12"));
        assert_eq!(action_server_group_ref(&chgrp), None);
        assert_eq!(action_server_group_ref(&perm), None);
        assert_eq!(
            action_server_group_ref(&ScenarioAction::RequestTalkPower),
            None
        );
    }

    /// Serde de las 5 variantes nuevas: JSON externamente etiquetado con
    /// sus campos exactos, roundtrip completo, y `target: {}` /
    /// `scratch_group: {}` deserializan con defaults (el JSON de ANTES de
    /// la Fase 2 sigue cargando igual).
    #[test]
    fn acciones_nuevas_serde_roundtrip_y_esquema_viejo_carga_igual() {
        let case = ScenarioCase {
            name: "moderador".to_owned(),
            as_server_groups: vec![12],
            as_channel_group: None,
            target: Some(ScenarioTarget {
                as_server_groups: vec![],
                as_channel_group: None,
            }),
            scratch_group: Some(ScenarioScratch { copy_from: None }),
            actions: vec![
                ScenarioAction::AddToServerGroup {
                    group: "Miembros".to_owned(),
                },
                ScenarioAction::RemoveFromServerGroup {
                    group: "384".to_owned(),
                },
                ScenarioAction::SetChannelGroup {
                    group: "Nuevo".to_owned(),
                    path: "Lobby".to_owned(),
                },
                ScenarioAction::SetClientPermission {
                    name: "i_client_talk_power".to_owned(),
                    value: 40,
                },
                ScenarioAction::SetGroupPermission {
                    name: "b_channel_create_temporary".to_owned(),
                    value: 1,
                },
            ],
            expect: Expect::All(ExpectedOutcome::Any),
        };
        let v = serde_json::to_value(&case).expect("serialize");
        assert_eq!(
            v["actions"][0],
            serde_json::json!({ "AddToServerGroup": { "group": "Miembros" } })
        );
        assert_eq!(
            v["actions"][1],
            serde_json::json!({ "RemoveFromServerGroup": { "group": "384" } })
        );
        assert_eq!(
            v["actions"][2],
            serde_json::json!({ "SetChannelGroup": { "group": "Nuevo", "path": "Lobby" } })
        );
        assert_eq!(
            v["actions"][3],
            serde_json::json!({
                "SetClientPermission": { "name": "i_client_talk_power", "value": 40 }
            })
        );
        assert_eq!(
            v["actions"][4],
            serde_json::json!({
                "SetGroupPermission": { "name": "b_channel_create_temporary", "value": 1 }
            })
        );
        let back: ScenarioCase = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back, case);

        // `target: {}` y `scratch_group: {}` vacíos: defaults (None/vec![]).
        let pelado: ScenarioCase = serde_json::from_value(serde_json::json!({
            "name": "mod",
            "as_server_groups": [12],
            "target": {},
            "scratch_group": {},
            "actions": [{ "AddToServerGroup": { "group": "M" } }],
            "expect": "any",
        }))
        .expect("targets vacíos");
        assert_eq!(
            pelado.target.as_ref().map(|t| t.as_server_groups.clone()),
            Some(vec![])
        );
        assert_eq!(
            pelado
                .scratch_group
                .as_ref()
                .and_then(|s| s.copy_from.clone()),
            None
        );

        // El esquema de ANTES de la Fase 2 (sin las variantes nuevas) sigue
        // cargando sin cambios.
        let viejo: ScenarioCase = serde_json::from_value(serde_json::json!({
            "name": "old",
            "as_server_groups": [],
            "actions": [
                { "JoinChannel": { "path": "Lobby", "password": null } },
                "RequestTalkPower"
            ],
            "expect": "any",
        }))
        .expect("esquema viejo");
        assert_eq!(viejo.actions.len(), 2);
    }

    /// G4 PRE-FLIGHT de las acciones de rangos (Fase 2): un
    /// `AddToServerGroup` cuyo `group` es el sgid protegido (numérico)
    /// produce UNA fila `(setup)` "validate action groups (G4)" y NADA se
    /// conecta (mismo patrón que el G5 de nombres).
    #[tokio::test]
    async fn g4_de_los_grupos_de_las_acciones_es_una_fila_setup() {
        let dir = TempDir::new("scenario-g4-actions");
        let admin = Arc::new(GuardedApi::new(
            FakeServer::new(),
            GuardConfig {
                protected_server_groups: vec![9],
                editor_cldbid: 1,
                ..GuardConfig::default()
            },
        ));
        let manager = manager_failing(admin.clone(), &dir, 4);

        let case = ScenarioCase {
            name: "grant-sa".to_owned(),
            as_server_groups: vec![],
            as_channel_group: None,
            target: Some(ScenarioTarget {
                as_server_groups: vec![],
                as_channel_group: None,
            }),
            scratch_group: None,
            actions: vec![ScenarioAction::AddToServerGroup {
                group: "9".to_owned(),
            }],
            expect: Expect::All(ExpectedOutcome::Any),
        };
        let result = run_case(&manager, &admin, &case, &CatalogView::default())
            .await
            .expect("el fallo de setup es una fila, NO un Err");
        assert!(!result.pass);
        assert_eq!(result.rows.len(), 1, "UNA fila, sin filas por acción");
        assert_eq!(result.rows[0].action, "(setup)");
        assert!(
            result.rows[0]
                .actual
                .contains("validate action groups (G4)")
                && result.rows[0].actual.contains("G4")
                && result.rows[0].actual.contains('9'),
            "nombra la etapa, la regla y el sgid: {}",
            result.rows[0].actual
        );
        assert!(
            result.rows[0].actual.contains("Spanish:"),
            "bilingüe: {}",
            result.rows[0].actual
        );
        assert!(manager.live_probes().is_empty(), "nada se conectó");
        assert!(
            crate::probe::state::load_state(&dir.path().join("probes_state.json"))
                .expect("load")
                .is_empty()
        );
    }

    /// El G4 de acciones resuelve también por NOMBRE contra el listado de
    /// la admin; un grupo NO protegido pasa el pre-vuelo (el caso llega
    /// hasta el spawn del actor, que falla con la fábrica offline → Err
    /// real, NO fila setup).
    #[tokio::test]
    async fn g4_de_acciones_resuelve_nombres_y_deja_pasar_los_normales() {
        let dir = TempDir::new("scenario-g4-actions-name");
        let server = FakeServer::new();
        server.add_group(crate::model::Group {
            kind: GroupKind::Server,
            id: 9,
            name: "Server Admin".to_owned(),
            type_: None,
        });
        let admin = Arc::new(GuardedApi::new(
            server,
            GuardConfig {
                protected_server_groups: vec![9],
                editor_cldbid: 1,
                ..GuardConfig::default()
            },
        ));
        let manager = manager_failing(admin.clone(), &dir, 4);

        // Por nombre protegido → fila setup.
        let case = ScenarioCase {
            name: "grant-sa-name".to_owned(),
            as_server_groups: vec![],
            as_channel_group: None,
            target: Some(ScenarioTarget {
                as_server_groups: vec![],
                as_channel_group: None,
            }),
            scratch_group: None,
            actions: vec![ScenarioAction::AddToServerGroup {
                group: "Server Admin".to_owned(),
            }],
            expect: Expect::All(ExpectedOutcome::Any),
        };
        let result = run_case(&manager, &admin, &case, &CatalogView::default())
            .await
            .expect("fila setup");
        assert!(!result.pass);
        assert_eq!(result.rows[0].action, "(setup)");
        assert!(
            result.rows[0].actual.contains("G4"),
            "{}",
            result.rows[0].actual
        );

        // Grupo normal (12): el pre-vuelo pasa y el caso llega al spawn.
        let case = ScenarioCase {
            name: "grant-ok".to_owned(),
            as_server_groups: vec![],
            as_channel_group: None,
            target: Some(ScenarioTarget {
                as_server_groups: vec![],
                as_channel_group: None,
            }),
            scratch_group: None,
            actions: vec![ScenarioAction::AddToServerGroup {
                group: "12".to_owned(),
            }],
            expect: Expect::All(ExpectedOutcome::Any),
        };
        let cause = run_case(&manager, &admin, &case, &CatalogView::default())
            .await
            .expect_err("pre-vuelo pasó; el spawn offline falla con Err real");
        assert!(
            matches!(cause, ProbeError::Connect(_)),
            "NO fue un bloqueo de setup: {cause:?}"
        );
    }

    /// Summary y render EN/ES de las filas nuevas (resumen compacto EN,
    /// tabla ES traducida — patrón D10).
    #[test]
    fn filas_nuevas_renderizan_en_es() {
        let case = ScenarioCase {
            name: "mod".to_owned(),
            as_server_groups: vec![],
            as_channel_group: None,
            target: None,
            scratch_group: None,
            actions: vec![
                ScenarioAction::AddToServerGroup {
                    group: "Miembros".to_owned(),
                },
                ScenarioAction::RemoveFromServerGroup {
                    group: "12".to_owned(),
                },
                ScenarioAction::SetChannelGroup {
                    group: "Nuevo".to_owned(),
                    path: "Lobby".to_owned(),
                },
                ScenarioAction::SetClientPermission {
                    name: "i_client_talk_power".to_owned(),
                    value: 40,
                },
                ScenarioAction::SetGroupPermission {
                    name: "b_channel_create_temporary".to_owned(),
                    value: 1,
                },
            ],
            expect: Expect::Per(vec![
                ExpectedOutcome::Any,
                ExpectedOutcome::Any,
                ExpectedOutcome::Any,
                ExpectedOutcome::Denied,
                ExpectedOutcome::Any,
            ]),
        };
        let outcomes = vec![
            Some(allowed("added sgid=12 to cldbid=5")),
            Some(allowed("removed sgid=12 from cldbid=5")),
            Some(allowed("set channel group cgid=8 cid=9 for cldbid=5")),
            Some(denied(Some("i_permission_modify_power"))),
            Some(errored()),
        ];
        let result = evaluate(&case, &outcomes, &CatalogView::default());
        let en = result.render_table();
        assert!(en.contains("AddToServerGroup 'Miembros'"), "{en}");
        assert!(en.contains("RemoveFromServerGroup '12'"), "{en}");
        assert!(en.contains("SetChannelGroup 'Nuevo' on 'Lobby'"), "{en}");
        assert!(
            en.contains("SetClientPermission i_client_talk_power=40"),
            "{en}"
        );
        assert!(
            en.contains("SetGroupPermission b_channel_create_temporary=1 (scratch)"),
            "{en}"
        );
        assert!(en.contains("DENIED (i_permission_modify_power)"), "{en}");
        assert!(
            en.contains("SUMMARY: case 'mod' — PASS (5/5 actions)"),
            "{en}"
        );
        let es = result.render_table_es();
        assert!(es.contains("acción AddToServerGroup 'Miembros'"), "{es}");
        assert!(es.contains("esperado CUALQUIERA"), "{es}");
        assert!(
            es.contains("acción SetClientPermission i_client_talk_power=40 | esperado DENEGADO"),
            "{es}"
        );
        assert!(es.contains("RESUMEN: caso 'mod'"), "{es}");
    }
}
