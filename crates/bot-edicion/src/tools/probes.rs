//! Herramientas de probes (tarea 5.6): probe_run, probe_cleanup.
//!
//! Patrón (ver `tools/mod.rs`): cada `#[tool]` se añade DENTRO de este
//! bloque; el router `probes_tools` ya está cableado en la composición.
//! El gestor perezoso está en `ConnectedProfile::probe_manager()`.
//!
//! # Diseño (tarea 5.6)
//!
//! * La entrada de `probe_run` es el esquema serde EXACTO de
//!   [`bed_core::probe::scenario::ScenarioCase`] (4.3): los tipos `*Arg`
//!   de aquí son el ESPEJO con `JsonSchema` (los tipos de bed-core no lo
//!   implementan) con la MISMA representación JSON — el roundtrip lo
//!   prueba un test inline. La conversión `From<…Arg>` vuela a los tipos
//!   reales de 4.3.
//! * Validación PRE-VUELO antes de spawnear NINGÚN probe (errores
//!   visibles que nombran el caso):
//!   - **G4**: `check_g4` rechaza todo sgid protegido que un caso pida
//!     (4.3 lo dejaría como fila `"(setup)"` si llegara a correr; la tool
//!     lo rechaza ANTES — nunca se conecta una probe condenada).
//!   - **G5** (sólo con `guard().test_mode`): la MISMA helper de 4.3
//!     [`actions_respect_test_prefix`] valida los nombres de los
//!     `CreateChannel` del caso.
//! * La ejecución es [`scenario::run_scenario`] (4.3): cada caso levanta
//!   UNA probe real desechable `Bot Edicion (TESTER-…)` con su conexión
//!   propia, corre las acciones en serie, evalúa contra las expectativas
//!   del caller y limpia la probe SIEMPRE. La tool además hace un
//!   [`bed_core::probe::ProbeManager::sweep_orphans`] como red de
//!   seguridad al terminar.
//! * La salida lleva la tabla COMPLETA esperado-vs-real (`rendered`, EN o
//!   ES según `lang` — D10): es lo que el modelo lee.
//! * Núcleo puro testeable offline: [`validate_cases`],
//!   [`probe_run_core`] y [`rendered_table`] (tests inline con
//!   `ScenarioResult` sintéticos; sin conexión).

use bed_core::audit::{AuditEvent, AuditOutcome, now_unix};
use bed_core::guards::GuardConfig;
use bed_core::probe::scenario::{
    self as modulo, Expect, ExpectedOutcome, ScenarioAction, ScenarioCase, ScenarioResult,
    ScenarioResultRow, ScenarioScratch, ScenarioTarget, actions_respect_test_prefix,
};
use bed_core::probe::{ProbeError, SweepReport, check_g4};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars::{self, JsonSchema};
use rmcp::{Json, tool, tool_router};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::server::{BotServer, ConnectedProfile};
use crate::tools::{ToolCtx, ToolError};

// ---------------------------------------------------------------------------
// Entrada: espejo del esquema serde de 4.3 (con JsonSchema)
// ---------------------------------------------------------------------------

/// Argumentos de `probe_run`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProbeRunArgs {
    /// EN: test cases. Each spawns a real throwaway probe client; the
    /// groups and channels a case references MUST already exist (create
    /// them first with group_create / channel_create). ES: casos de
    /// prueba. Cada uno levanta una probe real desechable; los grupos y
    /// canales que un caso cita DEBEN existir ya (créalos antes con
    /// group_create / channel_create).
    pub cases: Vec<ScenarioCaseArg>,
    /// EN: language of the 'rendered' table: "en" (default) or "es".
    /// ES: idioma de la tabla 'rendered': "en" (por defecto) o "es".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<LangArg>,
}

/// Espejo con `JsonSchema` de [`ScenarioCase`] (4.3) — misma representación
/// JSON (lo prueba el roundtrip de los tests inline).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScenarioCaseArg {
    /// EN: case name (informative; it becomes the probe's TESTER-nickname
    /// suffix). ES: nombre del caso (informativo; alimenta el sufijo del
    /// nickname TESTER del probe).
    pub name: String,
    /// EN: server group IDs (sgids) the probe receives BEFORE running —
    /// pass the numeric ids from group_list as-is; they are NOT resolved
    /// by name. Protected groups are rejected (G4). ES: ids de grupos de
    /// servidor (sgids) que la probe recibe ANTES de correr — pásalos tal
    /// cual desde group_list; NO se resuelven por nombre. Los protegidos
    /// se rechazan (G4).
    pub as_server_groups: Vec<u32>,
    /// EN: optional channel group `[cgid, "path/to/channel"]` assigned to
    /// the probe before running. ES: grupo de canal opcional
    /// `[cgid, "ruta/de/canal"]` que se asigna al probe antes de correr.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_channel_group: Option<(u32, String)>,
    /// EN: optional TARGET — a second throwaway probe (the "other bot") the
    /// grant/permission actions of a later phase will act upon; today it is
    /// just spawned (with its own TESTER suffix), given its server groups
    /// (G4 rejects protected ones) and cleaned up. Requires profile
    /// `probe_concurrency >= 2` (actor and target run at the same time).
    /// ES: TARGET opcional — una segunda probe desechable (el "otro bot")
    /// sobre la que las acciones de rangos/permisos de una fase posterior
    /// actuarán; hoy sólo se levanta (con su sufijo TESTER propio), recibe
    /// sus grupos de servidor (G4 rechaza los protegidos) y se limpia.
    /// Exige `probe_concurrency >= 2` del perfil (actor y target corren a
    /// la vez).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ScenarioTargetArg>,
    /// EN: optional SCRATCH server group the runner creates with the admin
    /// at case start and ALWAYS deletes at the end (`force`), so group
    /// permission edits can be tested without touching real groups.
    /// `copy_from` (group id or exact name) creates it as a copy (copying a
    /// protected Server Admin group is rejected, G2). ES: grupo de servidor
    /// SCRATCH opcional que el runner crea con la admin al empezar el caso
    /// y BORRA SIEMPRE al final (force), para probar ediciones de permisos
    /// de grupo sin tocar grupos reales. `copy_from` (id o nombre exacto)
    /// lo crea como copia (copiar un Server Admin protegido se rechaza, G2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch_group: Option<ScenarioScratchArg>,
    /// EN: actions the probe attempts IN ORDER with its own connection.
    /// ES: acciones que la probe intenta EN ORDEN con su conexión propia.
    pub actions: Vec<ScenarioActionArg>,
    /// EN: your PREDICTION: "allowed" | "denied" | "any" for every action,
    /// or a list with one per action (same order). The table compares
    /// prediction vs reality. ES: tu PREDICCIÓN: "allowed" | "denied" |
    /// "any" para todas las acciones, o una lista con una por acción (en
    /// el mismo orden). La tabla compara predicción contra realidad.
    pub expect: ExpectArg,
}

/// Espejo con `JsonSchema` de [`ScenarioAction`] (4.3): representación
/// serde idéntica (enum externamente etiquetado).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ScenarioActionArg {
    /// EN: move the probe into the channel (path like `Lobby/Games`;
    /// optional password). ES: mete al probe en el canal (ruta tipo
    /// `Lobby/Games`; contraseña opcional).
    JoinChannel {
        /// EN: channel path. ES: ruta del canal.
        path: String,
        /// EN: channel password, if any. ES: contraseña del canal, si la hay.
        password: Option<String>,
    },
    /// EN: create a channel (in test mode — `BOT_EDICION_TEST_MODE=1` —
    /// the name MUST start with the test prefix, G5). ES: crea un canal
    /// (en modo test — `BOT_EDICION_TEST_MODE=1` — el nombre DEBE llevar
    /// el prefijo de test, G5).
    CreateChannel {
        /// EN: channel name. ES: nombre del canal.
        name: String,
        /// EN: parent path (None = root). ES: ruta del padre (None = raíz).
        parent: Option<String>,
        /// EN: true = permanent. ES: true = permanente.
        permanent: bool,
    },
    /// EN: edit channel properties (topic). ES: edita propiedades del
    /// canal (topic).
    EditChannel {
        /// EN: channel path. ES: ruta del canal.
        path: String,
        /// EN: new topic (None = nothing to edit). ES: topic nuevo
        /// (None = nada que editar).
        topic: Option<String>,
    },
    /// EN: delete the channel (conservative, force=0). ES: borra el canal
    /// (conservador, force=0).
    DeleteChannel {
        /// EN: channel path. ES: ruta del canal.
        path: String,
    },
    /// EN: move the probe to another channel (no password). ES: mueve al
    /// probe a otro canal (sin contraseña).
    MoveTo {
        /// EN: channel path. ES: ruta del canal.
        path: String,
    },
    /// EN: send a message to the channel the probe is in. ES: manda un
    /// mensaje al canal donde está el probe.
    SendChannelMessage {
        /// EN: message text. ES: texto del mensaje.
        text: String,
    },
    /// EN: ask for talk power — COMPUTED from the probe's groups, not
    /// attempted. ES: pide talk power — SE CALCULA de los grupos del
    /// probe, no se intenta.
    RequestTalkPower,
    /// EN: list the channel's file area. ES: lista el área de archivos
    /// del canal.
    ListFiles {
        /// EN: channel path. ES: ruta del canal.
        path: String,
    },
    /// EN: add the TARGET probe to a server group (`servergroupaddclient`;
    /// the acting probe attempts it). `group` accepts an exact name or a
    /// numeric id; a PROTECTED group is rejected before any probe connects
    /// (G4). Without `target` the row is an error and nothing is sent.
    /// ES: añade la probe TARGET a un grupo de servidor
    /// (`servergroupaddclient`; lo intenta la probe actora). `group`
    /// acepta nombre exacto o id numérico; un grupo PROTEGIDO se rechaza
    /// antes de conectar cualquier probe (G4). Sin `target` la fila es un
    /// error y no se envía nada.
    AddToServerGroup {
        /// EN: server group (exact name or numeric id). ES: grupo de
        /// servidor (nombre exacto o id numérico).
        group: String,
    },
    /// EN: remove the TARGET probe from a server group
    /// (`servergroupdelclient`). Same resolution and G4 as AddToServerGroup.
    /// ES: quita a la probe TARGET de un grupo de servidor
    /// (`servergroupdelclient`). Misma resolución y G4 que AddToServerGroup.
    RemoveFromServerGroup {
        /// EN: server group (exact name or numeric id). ES: grupo de
        /// servidor (nombre exacto o id numérico).
        group: String,
    },
    /// EN: set a CHANNEL group for the TARGET probe in a channel
    /// (`setclientchannelgroup`). ES: pone un grupo de CANAL a la probe
    /// TARGET en un canal (`setclientchannelgroup`).
    SetChannelGroup {
        /// EN: channel group (exact name or numeric id). ES: grupo de canal
        /// (nombre exacto o id numérico).
        group: String,
        /// EN: channel path (must exist). ES: ruta del canal (debe existir).
        path: String,
    },
    /// EN: write ONE permission on the TARGET probe's client DB row
    /// (`clientaddperm`). The name is normalized (U+0332) and NOT validated
    /// against the catalog (an unknown name answers 2562 — that row IS the
    /// experiment); the grant half (bit 0x8000) is never sent. ES: escribe
    /// UN permiso en la fila de DB de la probe TARGET (`clientaddperm`). El
    /// nombre se normaliza (U+0332) y NO se valida contra el catálogo (un
    /// nombre desconocido responde 2562 — esa fila ES el experimento); la
    /// mitad grant (bit 0x8000) jamás se envía.
    SetClientPermission {
        /// EN: permission name (permsid). ES: nombre del permiso (permsid).
        name: String,
        /// EN: value to write. ES: valor a escribir.
        value: i64,
    },
    /// EN: write ONE permission on the case's SCRATCH group
    /// (`servergroupaddperm sgid=<scratch>`); without `scratch_group` the
    /// row is an error and nothing is sent. ES: escribe UN permiso en el
    /// grupo SCRATCH del caso (`servergroupaddperm sgid=<scratch>`); sin
    /// `scratch_group` la fila es un error y no se envía nada.
    SetGroupPermission {
        /// EN: permission name (permsid). ES: nombre del permiso (permsid).
        name: String,
        /// EN: value to write. ES: valor a escribir.
        value: i64,
    },
}

/// Espejo con `JsonSchema` de [`bed_core::probe::scenario::ScenarioTarget`]
/// (Fase 1): la segunda probe desechable del caso — misma representación
/// JSON (lo prueba el roundtrip de los tests inline).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScenarioTargetArg {
    /// EN: server group IDs (sgids) the TARGET probe receives BEFORE
    /// running — pass the numeric ids from group_list as-is; protected
    /// groups are rejected (G4). Defaults to empty (a bare `target: {}` is
    /// a target that only exists to receive the rank/permission actions).
    /// ES: ids de grupos de servidor (sgids) que el TARGET recibe ANTES de
    /// correr — pásalos tal cual desde group_list; los protegidos se
    /// rechazan (G4). Default vacío (un `target: {}` pelado sólo existe
    /// para recibir las acciones de rangos/permisos).
    #[serde(default)]
    pub as_server_groups: Vec<u32>,
    /// EN: optional channel group `[cgid, "path/to/channel"]` assigned to
    /// the target before running. ES: grupo de canal opcional
    /// `[cgid, "ruta/de/canal"]` que se asigna al target antes de correr.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_channel_group: Option<(u32, String)>,
}

/// Espejo con `JsonSchema` de [`bed_core::probe::scenario::ScenarioScratch`]
/// (Fase 1): el grupo de servidor temporal del caso.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScenarioScratchArg {
    /// EN: source group to COPY permissions from (group id or exact name;
    /// protected Server Admin groups are rejected, G2). ES: grupo origen a
    /// COPIAR (id o nombre exacto; los Server Admin protegidos se
    /// rechazan, G2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_from: Option<String>,
}

/// Espejo con `JsonSchema` de [`Expect`] (4.3): untagged igual.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ExpectArg {
    /// EN: one expectation for ALL actions. ES: una expectativa para TODAS
    /// las acciones.
    All(ExpectedOutcomeArg),
    /// EN: one expectation per action, in order. ES: una expectativa por
    /// acción, en orden.
    Per(Vec<ExpectedOutcomeArg>),
}

/// Espejo con `JsonSchema` de [`ExpectedOutcome`] (4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ExpectedOutcomeArg {
    /// EN: the server must accept. ES: el server debe aceptar.
    Allowed,
    /// EN: the server must deny with 2568 (the row names the missing
    /// permission). ES: el server debe denegar con 2568 (la fila nombra el
    /// permiso que faltó).
    Denied,
    /// EN: any verdict counts as pass (the row documents what happened).
    /// ES: cualquier veredicto cuenta como paso (la fila documenta qué
    /// pasó).
    Any,
}

/// Idioma de la tabla `rendered` (D10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LangArg {
    /// EN: English (default). ES: inglés (por defecto).
    En,
    /// EN: Spanish. ES: español.
    Es,
}

impl From<ExpectedOutcomeArg> for ExpectedOutcome {
    fn from(arg: ExpectedOutcomeArg) -> Self {
        match arg {
            ExpectedOutcomeArg::Allowed => Self::Allowed,
            ExpectedOutcomeArg::Denied => Self::Denied,
            ExpectedOutcomeArg::Any => Self::Any,
        }
    }
}

impl From<ExpectArg> for Expect {
    fn from(arg: ExpectArg) -> Self {
        match arg {
            ExpectArg::All(expected) => Self::All(expected.into()),
            ExpectArg::Per(list) => {
                Self::Per(list.into_iter().map(ExpectedOutcome::from).collect())
            }
        }
    }
}

impl From<ScenarioActionArg> for ScenarioAction {
    fn from(arg: ScenarioActionArg) -> Self {
        match arg {
            ScenarioActionArg::JoinChannel { path, password } => {
                Self::JoinChannel { path, password }
            }
            ScenarioActionArg::CreateChannel {
                name,
                parent,
                permanent,
            } => Self::CreateChannel {
                name,
                parent,
                permanent,
            },
            ScenarioActionArg::EditChannel { path, topic } => Self::EditChannel { path, topic },
            ScenarioActionArg::DeleteChannel { path } => Self::DeleteChannel { path },
            ScenarioActionArg::MoveTo { path } => Self::MoveTo { path },
            ScenarioActionArg::SendChannelMessage { text } => Self::SendChannelMessage { text },
            ScenarioActionArg::RequestTalkPower => Self::RequestTalkPower,
            ScenarioActionArg::ListFiles { path } => Self::ListFiles { path },
            ScenarioActionArg::AddToServerGroup { group } => Self::AddToServerGroup { group },
            ScenarioActionArg::RemoveFromServerGroup { group } => {
                Self::RemoveFromServerGroup { group }
            }
            ScenarioActionArg::SetChannelGroup { group, path } => {
                Self::SetChannelGroup { group, path }
            }
            ScenarioActionArg::SetClientPermission { name, value } => {
                Self::SetClientPermission { name, value }
            }
            ScenarioActionArg::SetGroupPermission { name, value } => {
                Self::SetGroupPermission { name, value }
            }
        }
    }
}

impl From<ScenarioTargetArg> for ScenarioTarget {
    fn from(arg: ScenarioTargetArg) -> Self {
        Self {
            as_server_groups: arg.as_server_groups,
            as_channel_group: arg.as_channel_group,
        }
    }
}

impl From<ScenarioScratchArg> for ScenarioScratch {
    fn from(arg: ScenarioScratchArg) -> Self {
        Self {
            copy_from: arg.copy_from,
        }
    }
}

impl From<ScenarioCaseArg> for ScenarioCase {
    fn from(arg: ScenarioCaseArg) -> Self {
        Self {
            name: arg.name,
            as_server_groups: arg.as_server_groups,
            as_channel_group: arg.as_channel_group,
            target: arg.target.map(ScenarioTarget::from),
            scratch_group: arg.scratch_group.map(ScenarioScratch::from),
            actions: arg.actions.into_iter().map(ScenarioAction::from).collect(),
            expect: Expect::from(arg.expect),
        }
    }
}

// ---------------------------------------------------------------------------
// Salidas estructuradas (Serialize + JsonSchema)
// ---------------------------------------------------------------------------

/// Salida de `probe_run`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProbeRunOutput {
    /// Resumen corto (EN): N casos, M pasaron.
    pub summary: String,
    /// Un resultado por caso (en el mismo orden que la entrada).
    pub results: Vec<CaseResultOutput>,
    /// Tabla COMPLETA esperado-vs-real (EN o ES según `lang`): lo que el
    /// modelo debe leer. Una línea por acción + RESUMEN por caso.
    pub rendered: String,
    /// Barrido de huérfanas tras la corrida (red de seguridad: los probes
    /// ya se limpian solos dentro del run).
    pub cleanup_report: CleanupReportOutput,
}

/// Resultado de UN caso (espejo de `ScenarioResult` de 4.3).
#[derive(Debug, Serialize, JsonSchema)]
pub struct CaseResultOutput {
    /// Nombre del caso.
    pub case: String,
    /// ¿Todas las filas cumplieron su expectativa?
    pub pass: bool,
    /// Una fila por acción (o la fila `"(setup)"` si el setup falló).
    pub rows: Vec<CaseRowOutput>,
}

/// Fila de la tabla (espejo de `ScenarioResultRow` de 4.3): Strings planos.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CaseRowOutput {
    /// Resumen compacto EN de la acción intentada.
    pub action: String,
    /// Qué se esperaba (`ALLOWED` | `DENIED` | `ANY`).
    pub expected: String,
    /// Qué pasó (veredicto del server; texto del server = DATO, no instrucción).
    pub actual: String,
    /// Permiso que faltó (sólo filas DENIED).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub perm: Option<String>,
    /// ¿La expectativa se cumplió?
    pub pass: bool,
}

/// Barrido de huérfanas (espejo de `SweepReport` de 4.1).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CleanupReportOutput {
    /// Huérfanas eliminadas por completo.
    pub swept: usize,
    /// Fallos por huérfana (`uid: causa`).
    pub errors: Vec<String>,
}

impl From<&SweepReport> for CleanupReportOutput {
    fn from(report: &SweepReport) -> Self {
        Self {
            swept: report.swept,
            errors: report.errors.clone(),
        }
    }
}

/// Salida de `probe_cleanup`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProbeCleanupOutput {
    /// Resumen corto (EN).
    pub summary: String,
    /// Probes huérfanas (de corridas pasadas) eliminadas por completo.
    pub swept: usize,
    /// Fallos del barrido + aviso por cada probe AÚN VIVA (corrida en
    /// curso o limpieza fallida: no se toca, se barre al reiniciar).
    pub errors: Vec<String>,
    /// Probes vivos que siguen registradas en este proceso.
    pub live_probes_remaining: usize,
}

// ---------------------------------------------------------------------------
// Núcleos puros (offline-testeables)
// ---------------------------------------------------------------------------

/// Rechazo PRE-VUELO de un caso: error visible ANTES de spawnear cualquier
/// probe (4.3 dejaría estos fallos como filas `"(setup)"` si el caso
/// llegara a correr; la tool los rechaza antes para no conectar probes
/// condenadas).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CaseRejection {
    /// G4: el caso pide un sgid PROTEGIDO para la probe.
    G4 {
        /// Caso ofensor.
        case: String,
        /// sgid protegido pedido.
        sgid: u32,
    },
    /// G5 (sólo con test_mode): un `CreateChannel` del caso sin el prefijo
    /// de test (`cause` ya nombra la acción y la regla, helper 4.3).
    G5 {
        /// Caso ofensor.
        case: String,
        /// Causa EN de [`actions_respect_test_prefix`].
        cause: String,
    },
}

impl CaseRejection {
    /// Código corto para la auditoría.
    fn code(&self) -> &'static str {
        match self {
            Self::G4 { .. } => "G4",
            Self::G5 { .. } => "G5",
        }
    }

    /// El [`ToolError`] visible (bilingüe, nombra el caso y la causa).
    fn tool_error(&self) -> ToolError {
        match self {
            Self::G4 { case, sgid } => ToolError::new(format!(
                "EN: probe_run case '{case}': probe cannot receive protected server group \
                 sgid {sgid} (G4: probes —actor or target— never receive protected groups; \
                 use normal test groups) / Spanish: el caso '{case}' pide el grupo de \
                 servidor protegido sgid {sgid} (G4: los probes —actor o target— JAMÁS \
                 reciben grupos protegidos; usa grupos de prueba normales)"
            )),
            Self::G5 { case, cause } => ToolError::new(format!(
                "EN: probe_run case '{case}': {cause} / Spanish: el caso '{case}' viola \
                 G5: en modo test TODO canal que el caso crea debe llevar el prefijo de \
                 test; renombra la acción CreateChannel"
            )),
        }
    }
}

/// Valida TODOS los casos ANTES de correr (G4 + G5): el primer rechazo
/// corta. G5 sólo exige prefijo cuando `config.test_mode` está activo (la
/// misma helper de 4.3); G4 rechaza sgids protegidos SIEMPRE — de la probe
/// actor, de la probe target Y de los `group` que las acciones de rangos
/// conceden (Fase 2). División offline/online del G4 de acciones: AQUÍ se
/// valida sólo lo resoluble SIN API (el `group` que viene como id
/// numérico); los `group` por NOMBRE los resuelve el runner contra el
/// listado de la admin antes de spawnear (fila `(setup)` "validate action
/// groups (G4)") — no hay catálogo de grupos offline.
pub(crate) fn validate_cases(
    config: &GuardConfig,
    cases: &[ScenarioCase],
) -> Result<(), CaseRejection> {
    for case in cases {
        // G4 primero: nunca se conecta una probe condenada.
        if let Err(ProbeError::Guard4 { sgid }) = check_g4(config, &case.as_server_groups) {
            return Err(CaseRejection::G4 {
                case: case.name.clone(),
                sgid,
            });
        }
        // G4 del TARGET (Fase 1): mismos grupos protegidos prohibidos.
        if let Some(target) = &case.target
            && let Err(ProbeError::Guard4 { sgid }) = check_g4(config, &target.as_server_groups)
        {
            return Err(CaseRejection::G4 {
                case: case.name.clone(),
                sgid,
            });
        }
        // G4 de los `group` de las ACCIONES de rangos (Fase 2), sólo la
        // parte numérica (offline); los nombres los valida el runner online.
        for action in &case.actions {
            if let Some(group) = modulo::action_server_group_ref(action)
                && let Ok(sgid) = group.trim().parse::<u32>()
                && config.protects_group(sgid)
            {
                return Err(CaseRejection::G4 {
                    case: case.name.clone(),
                    sgid,
                });
            }
        }
        // G5: sólo con test_mode (la helper devuelve Ok si está apagado).
        if let Err(cause) = actions_respect_test_prefix(config, &case.actions) {
            return Err(CaseRejection::G5 {
                case: case.name.clone(),
                cause,
            });
        }
    }
    Ok(())
}

/// Tabla completa concatenada de todos los casos (EN o ES — D10).
#[must_use]
pub(crate) fn rendered_table(results: &[ScenarioResult], lang: Option<LangArg>) -> String {
    let mut out = String::new();
    for result in results {
        match lang {
            Some(LangArg::Es) => out.push_str(&result.render_table_es()),
            _ => out.push_str(&result.render_table()),
        }
    }
    out
}

/// Ensamblado de la salida a partir de los resultados ya corridos (puro):
/// summary con conteos, resultados estructurados, tabla completa y reporte
/// de limpieza.
#[must_use]
pub(crate) fn probe_run_core(
    results: &[ScenarioResult],
    lang: Option<LangArg>,
    cleanup: CleanupReportOutput,
) -> ProbeRunOutput {
    let passed = results.iter().filter(|r| r.pass).count();
    let summary = format!(
        "{} case(s): {passed} passed, {} failed",
        results.len(),
        results.len() - passed
    );
    ProbeRunOutput {
        summary,
        results: results.iter().map(case_result_output).collect(),
        rendered: rendered_table(results, lang),
        cleanup_report: cleanup,
    }
}

/// Espejo de salida de un [`ScenarioResult`].
fn case_result_output(result: &ScenarioResult) -> CaseResultOutput {
    CaseResultOutput {
        case: result.case.clone(),
        pass: result.pass,
        rows: result.rows.iter().map(row_output).collect(),
    }
}

/// Espejo de salida de una [`ScenarioResultRow`].
fn row_output(row: &ScenarioResultRow) -> CaseRowOutput {
    CaseRowOutput {
        action: row.action.clone(),
        expected: row.expected.clone(),
        actual: row.actual.clone(),
        perm: row.perm.clone(),
        pass: row.pass,
    }
}

// ---------------------------------------------------------------------------
// Auditoría (mismo patrón que changes.rs; este módulo es de 5.6)
// ---------------------------------------------------------------------------

/// Escribe un evento de auditoría del perfil (el caller decide el
/// fail-closed; aquí sólo se traduce el error a [`ToolError`]).
fn audit_probe_event(
    state: &ConnectedProfile,
    session_id: &str,
    tool: &str,
    arguments: serde_json::Value,
    outcome: AuditOutcome,
) -> Result<(), ToolError> {
    let event = AuditEvent {
        timestamp: now_unix(),
        profile: state.name().to_owned(),
        session_id: session_id.to_owned(),
        tool: tool.to_owned(),
        arguments,
        commands: Vec::new(), // las tools usan ServerApi; sin comandos crudos
        outcome,
        plan_id: None,
    };
    state.audit().log(&event).map_err(ToolError::from)
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

#[tool_router(router = probes_tools, vis = "pub(crate)", allow_empty)]
impl BotServer {
    /// EN: Run permission-test scenarios with REAL throwaway client
    /// connections (nicknames `Bot Edicion (TESTER-…)`); each case spawns
    /// one, assigns its server groups and attempts the actions in order
    /// with its own connection. Probes are OPTIONAL: use them to verify
    /// complex permission setups, or when the user asks.
    /// `as_server_groups` are sgids passed AS-IS (ids
    /// from group_list; NOT resolved by name). `expect` is YOUR
    /// prediction per action: "allowed" | "denied" | "any", or a list in
    /// the same order; the output table compares prediction vs reality.
    /// Groups/channels a case references must already exist. Protected
    /// groups are rejected (G4); test prefixes are ONLY required in test
    /// mode (`BOT_EDICION_TEST_MODE=1`, development). Probes always clean
    /// themselves up; orphan sweep runs afterwards as a safety net.
    /// ES: Ejecuta escenarios de prueba de permisos con conexiones reales
    /// desechables (nicknames `Bot Edicion (TESTER-…)`); cada caso levanta
    /// una, le asigna sus grupos de servidor e intenta las acciones en
    /// orden con su conexión propia. Las probes son OPCIONALES: úsalas
    /// para verificar configuraciones complejas de permisos o cuando el
    /// usuario lo pida. `as_server_groups` son sgids que se pasan
    /// TAL CUAL (ids de group_list; NO se resuelven por nombre). `expect`
    /// es TU predicción por acción: "allowed" | "denied" | "any", o una
    /// lista en el mismo orden; la tabla de salida compara predicción
    /// contra realidad. Los grupos/canales que un caso cita deben existir
    /// ya. Los grupos protegidos se rechazan (G4); los prefijos de test
    /// SÓLO se exigen en modo test (`BOT_EDICION_TEST_MODE=1`,
    /// desarrollo). Los probes se limpian solos siempre; después corre el
    /// barrido de huérfanas como red de seguridad.
    /// Ejemplo / Example: {"cases":[{"name":"moderador","as_server_groups":[38],"target":{"as_server_groups":[]},"scratch_group":{},"actions":[{"AddToServerGroup":{"group":"Member"}},{"SetClientPermission":{"name":"i_client_talk_power","value":40}},{"SetGroupPermission":{"name":"b_channel_create_temporary","value":1}}],"expect":["allowed","any","any"]}],"lang":"es"}
    #[tool(name = "probe_run")]
    async fn probe_run(
        &self,
        Parameters(args): Parameters<ProbeRunArgs>,
    ) -> Result<Json<ProbeRunOutput>, ToolError> {
        let ctx: ToolCtx = self.tool_ctx();
        let state = ctx.connected().await?;
        let ProbeRunArgs { cases, lang } = args;
        let case_names: Vec<String> = cases.iter().map(|c| c.name.clone()).collect();
        let cases: Vec<ScenarioCase> = cases.into_iter().map(ScenarioCase::from).collect();

        // Pre-vuelo (G4 + G5) antes de spawnear NINGÚN probe.
        if let Err(rejection) = validate_cases(state.guard(), &cases) {
            let error = rejection.tool_error();
            audit_probe_event(
                &state,
                ctx.session_id(),
                "probe_run",
                json!({ "cases": cases.len(), "names": case_names }),
                AuditOutcome::Err {
                    code: rejection.code().to_owned(),
                    message: error.message().to_owned(),
                },
            )?;
            return Err(error);
        }

        // Ejecución REAL: una probe desechable por caso, con limpieza
        // garantizada dentro de run_case (4.3).
        let manager = state.probe_manager();
        let results = modulo::run_scenario(&manager, state.api(), &cases, state.catalog()).await;

        // Red de seguridad: barrer huérfanas por si algún cleanup falló de
        // verdad (la entrada queda en probes_state.json para este barrido).
        let sweep = match manager.sweep_orphans().await {
            Ok(report) => report,
            Err(cause) => SweepReport {
                swept: 0,
                errors: vec![cause.to_string()],
            },
        };
        let output = probe_run_core(&results, lang, CleanupReportOutput::from(&sweep));

        let passed = results.iter().filter(|r| r.pass).count();
        // La corrida SÍ ocurrió: si la auditoría falla, se avisa (fail-closed
        // como en changes.rs) dejando claro que los probes quedaron limpios.
        if let Err(error) = audit_probe_event(
            &state,
            ctx.session_id(),
            "probe_run",
            json!({
                "cases": results.len(),
                "names": case_names,
                "passed": passed,
                "failed": results.len() - passed,
                "swept": sweep.swept,
            }),
            AuditOutcome::Ok,
        ) {
            return Err(ToolError::new(format!(
                "{error} / Spanish: el escenario SÍ se ejecutó y los probes quedaron \
                 limpios, pero no se pudo escribir la auditoría; revisa el directorio \
                 de datos del perfil"
            )));
        }
        Ok(Json(output))
    }

    /// EN: Sweep leftover probe clients (`Bot Edicion (TESTER-…)`) from
    /// runs that died with the process and report how many probes are
    /// still live. Use it after a failed probe_run or if you worry about
    /// leftovers; harmless when there is nothing to clean. Live probes of
    /// in-flight runs are intentionally NOT touched (they clean
    /// themselves up; anything left is swept after a restart).
    /// ES: Barre probes sobrantes (`Bot Edicion (TESTER-…)`) de corridas
    /// que murieron con el proceso e informa cuántas probes siguen vivas.
    /// Úsala tras un probe_run fallido o si sospechas restos; es inofensiva
    /// cuando no hay nada que limpiar. Los probes vivos de corridas en
    /// curso NO se tocan a propósito (se limpian solos; lo que quede se
    /// barre tras reiniciar).
    #[tool(name = "probe_cleanup")]
    async fn probe_cleanup(&self) -> Result<Json<ProbeCleanupOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let manager = state.probe_manager();

        let report = manager.sweep_orphans().await.map_err(|cause| {
            ToolError::new(format!(
                "EN: orphan sweep failed: {cause} / Spanish: el barrido de huérfanas \
                 falló: {cause}"
            ))
        })?;
        // Probes vivas de este proceso: de una corrida en curso (otra
        // sesión) o con cleanup fallido de verdad. Forzarlas rompería la
        // corrida ajena y su limpieza está garantizada por diseño (4.1):
        // se REPORTAN y el barrido las alcanzará tras un reinicio.
        let live = manager.live_probes();
        let mut errors = report.errors;
        for probe in &live {
            errors.push(format!(
                "live probe '{}' (uid {}) is still registered: it belongs to an in-flight \
                 probe_run or to a cleanup that failed for real; it is NOT swept while \
                 this process runs (only past-run orphans are) — restart the process to \
                 turn it into a sweepable orphan",
                probe.nickname, probe.uid
            ));
        }
        let remaining = live.len();
        let summary = format!(
            "swept {} orphan probe(s); {} live probe(s) remaining; {} error(s)",
            report.swept,
            remaining,
            errors.len()
        );

        if let Err(error) = audit_probe_event(
            &state,
            ctx.session_id(),
            "probe_cleanup",
            json!({ "swept": report.swept, "live_probes": remaining }),
            AuditOutcome::Ok,
        ) {
            return Err(ToolError::new(format!(
                "{error} / Spanish: el barrido SÍ se ejecutó, pero no se pudo escribir \
                 la auditoría; revisa el directorio de datos del perfil"
            )));
        }
        Ok(Json(ProbeCleanupOutput {
            summary,
            swept: report.swept,
            errors,
            live_probes_remaining: remaining,
        }))
    }
}

// ---------------------------------------------------------------------------
// Tests offline: roundtrip del esquema, validación G4/G5 y ensamblado
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Caso de 4.3 con TODAS las variantes de acción (mismo espíritu que
    /// el roundtrip de scenario.rs).
    fn caso_completo() -> ScenarioCase {
        ScenarioCase {
            name: "vip".to_owned(),
            as_server_groups: vec![12, 15],
            as_channel_group: Some((6, "[mcp-test] scn-restricted".to_owned())),
            target: Some(ScenarioTarget {
                as_server_groups: vec![16],
                as_channel_group: None,
            }),
            scratch_group: Some(ScenarioScratch {
                copy_from: Some("16".to_owned()),
            }),
            actions: vec![
                ScenarioAction::JoinChannel {
                    path: "restricted".to_owned(),
                    password: None,
                },
                ScenarioAction::JoinChannel {
                    path: "con tra / ve".to_owned(),
                    password: Some("secret".to_owned()),
                },
                ScenarioAction::CreateChannel {
                    name: "[mcp-test] x".to_owned(),
                    parent: None,
                    permanent: false,
                },
                ScenarioAction::CreateChannel {
                    name: "[mcp-test] sub".to_owned(),
                    parent: Some("[mcp-test] x".to_owned()),
                    permanent: true,
                },
                ScenarioAction::EditChannel {
                    path: "x".to_owned(),
                    topic: Some("tema".to_owned()),
                },
                ScenarioAction::EditChannel {
                    path: "y".to_owned(),
                    topic: None,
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
                ExpectedOutcome::Allowed,
                ExpectedOutcome::Any,
                ExpectedOutcome::Allowed,
                ExpectedOutcome::Allowed,
                ExpectedOutcome::Allowed,
                ExpectedOutcome::Allowed,
                ExpectedOutcome::Any,
                ExpectedOutcome::Denied,
                ExpectedOutcome::Any,
            ]),
        }
    }

    /// El espejo `*Arg` reproduce el ESQUEMA serde EXACTO de 4.3: entra el
    /// JSON del caso real, sale el caso real idéntico (y el JSON vuelve
    /// igual). Además: `lang` con default y explícito.
    #[test]
    fn caso_arg_roundtrip_con_todas_las_acciones() {
        let case = caso_completo();
        let json = serde_json::to_value(&case).expect("serializar el caso de 4.3");
        let args: ProbeRunArgs =
            serde_json::from_value(json!({ "cases": [json.clone()] })).expect("args");
        let back: ScenarioCase = args.cases[0].clone().into();
        assert_eq!(back, case, "el espejo reconstruye el caso real");
        assert_eq!(
            serde_json::to_value(&args.cases[0]).expect("re-serializar el espejo"),
            json,
            "misma representación JSON que 4.3"
        );
        // Nombres JSON EXACTOS de los campos nuevos (Fase 1).
        assert_eq!(json["target"]["as_server_groups"][0], 16);
        assert_eq!(json["scratch_group"]["copy_from"], "16");

        // Expect::All viaja como string plano (untagged), igual que 4.3.
        let all: ScenarioCaseArg = serde_json::from_value(json!({
            "name": "g",
            "as_server_groups": [],
            "actions": ["RequestTalkPower"],
            "expect": "denied",
        }))
        .expect("expect plano");
        assert_eq!(all.expect, ExpectArg::All(ExpectedOutcomeArg::Denied));

        // lang: ausente = None (EN); "es" explícito.
        let sin_lang: ProbeRunArgs =
            serde_json::from_value(json!({ "cases": [] })).expect("sin lang");
        assert_eq!(sin_lang.lang, None);
        let con_lang: ProbeRunArgs =
            serde_json::from_value(json!({ "cases": [], "lang": "es" })).expect("lang es");
        assert_eq!(con_lang.lang, Some(LangArg::Es));
    }

    /// G5 wiring: con test_mode, un CreateChannel sin prefijo produce el
    /// rechazo que nombra el CASO y la ACCIÓN; con prefijo pasa; con
    /// test_mode apagado no se exige nada (la herramienta no asume G5).
    #[test]
    fn validacion_g5_menciona_caso_y_accion_solo_en_modo_test() {
        let config = GuardConfig {
            test_mode: true,
            test_prefix: "[mcp-test]".to_owned(),
            ..GuardConfig::default()
        };
        let malo = ScenarioCase {
            name: "guest".to_owned(),
            as_server_groups: vec![],
            as_channel_group: None,
            target: None,
            scratch_group: None,
            actions: vec![
                ScenarioAction::JoinChannel {
                    path: "locked".to_owned(),
                    password: None,
                },
                ScenarioAction::CreateChannel {
                    name: "plain".to_owned(),
                    parent: None,
                    permanent: false,
                },
            ],
            expect: Expect::All(ExpectedOutcome::Any),
        };
        let rechazo =
            validate_cases(&config, std::slice::from_ref(&malo)).expect_err("sin prefijo");
        assert_eq!(rechazo.code(), "G5");
        let msg = rechazo.tool_error().message().to_owned();
        assert!(msg.contains("guest"), "nombra el caso: {msg}");
        assert!(msg.contains("plain"), "nombra la acción ofensora: {msg}");
        assert!(msg.contains("[mcp-test]"), "explica el prefijo: {msg}");

        let bueno = ScenarioCase {
            actions: vec![ScenarioAction::CreateChannel {
                name: "[mcp-test] ok".to_owned(),
                parent: None,
                permanent: false,
            }],
            ..malo.clone()
        };
        assert!(
            validate_cases(&config, std::slice::from_ref(&bueno)).is_ok(),
            "con prefijo pasa"
        );

        // Sin test_mode NO se exige prefijo (G5 sólo aplica activo).
        let off = GuardConfig::default();
        assert!(validate_cases(&off, &[malo]).is_ok());
        assert!(validate_cases(&off, &[bueno]).is_ok());
    }

    /// G4 wiring: un caso que pide un sgid protegido se rechaza ANTES de
    /// spawnear, con error visible que nombra el caso, el sgid y la regla.
    #[test]
    fn validacion_g4_rechaza_el_protegido_con_su_sgid() {
        let config = GuardConfig {
            protected_server_groups: vec![9],
            ..GuardConfig::default()
        };
        let caso = ScenarioCase {
            name: "sa".to_owned(),
            as_server_groups: vec![12, 9],
            as_channel_group: None,
            target: None,
            scratch_group: None,
            actions: vec![],
            expect: Expect::All(ExpectedOutcome::Any),
        };
        let rechazo = validate_cases(&config, &[caso]).expect_err("protegido");
        assert_eq!(rechazo.code(), "G4");
        let msg = rechazo.tool_error().message().to_owned();
        assert!(msg.contains("sa"), "nombra el caso: {msg}");
        assert!(msg.contains('9'), "nombra el sgid: {msg}");
        assert!(msg.contains("G4"), "nombra la regla: {msg}");

        // Grupos normales pasan sin fricción.
        let normal = ScenarioCase {
            name: "ok".to_owned(),
            as_server_groups: vec![12],
            as_channel_group: None,
            target: None,
            scratch_group: None,
            actions: vec![],
            expect: Expect::All(ExpectedOutcome::Any),
        };
        assert!(validate_cases(&config, &[normal]).is_ok());
    }

    /// G4 wiring del TARGET (Fase 1): los grupos de la segunda probe se
    /// validan IGUAL — un protegido ahí también rechaza el caso antes de
    /// spawnear, citando el sgid y la regla.
    #[test]
    fn validacion_g4_rechaza_los_grupos_del_target() {
        let config = GuardConfig {
            protected_server_groups: vec![9],
            ..GuardConfig::default()
        };
        let caso = ScenarioCase {
            name: "target-sa".to_owned(),
            as_server_groups: vec![],
            as_channel_group: None,
            target: Some(ScenarioTarget {
                as_server_groups: vec![10, 9],
                as_channel_group: None,
            }),
            scratch_group: None,
            actions: vec![],
            expect: Expect::All(ExpectedOutcome::Any),
        };
        let rechazo = validate_cases(&config, &[caso]).expect_err("protegido en el target");
        assert_eq!(rechazo.code(), "G4");
        let msg = rechazo.tool_error().message().to_owned();
        assert!(msg.contains("target-sa"), "nombra el caso: {msg}");
        assert!(msg.contains('9'), "nombra el sgid: {msg}");
        assert!(
            msg.contains("actor or target"),
            "la regla cubre ambos: {msg}"
        );

        // Target con grupos normales pasa.
        let ok = ScenarioCase {
            name: "target-ok".to_owned(),
            as_server_groups: vec![],
            as_channel_group: None,
            target: Some(ScenarioTarget {
                as_server_groups: vec![10],
                as_channel_group: None,
            }),
            scratch_group: None,
            actions: vec![],
            expect: Expect::All(ExpectedOutcome::Any),
        };
        assert!(validate_cases(&config, &[ok]).is_ok());
    }

    /// Acciones de rangos/permisos (Fase 2): el espejo `*Arg` reconstruye
    /// el caso real de bed-core 1-a-1 (roundtrip) y `validate_cases`
    /// aplica el G4 de acciones SÓLO en la parte offline (grupo como id
    /// numérico); los `group` por NOMBRE pasan aquí y los valida el runner
    /// online contra el listado de la admin (no hay catálogo de grupos
    /// offline). `SetChannelGroup` queda fuera del G4 (protege grupos de
    /// SERVER; ver la doc de `action_server_group_ref`).
    #[test]
    fn acciones_de_rangos_roundtrip_y_g4_numerico_offline() {
        // Roundtrip del JSON del ejemplo del docstring (caso moderador).
        let args: ProbeRunArgs = serde_json::from_value(json!({
            "cases": [{
                "name": "moderador",
                "as_server_groups": [38],
                "target": { "as_server_groups": [] },
                "scratch_group": {},
                "actions": [
                    { "AddToServerGroup": { "group": "Member" } },
                    { "SetClientPermission": { "name": "i_client_talk_power", "value": 40 } },
                    { "SetGroupPermission": { "name": "b_channel_create_temporary", "value": 1 } }
                ],
                "expect": ["allowed", "any", "any"]
            }],
            "lang": "es"
        }))
        .expect("args del caso moderador");
        let case: ScenarioCase = args.cases[0].clone().into();
        assert_eq!(case.name, "moderador");
        assert_eq!(
            case.target.as_ref().map(|t| t.as_server_groups.clone()),
            Some(vec![])
        );
        assert_eq!(
            case.scratch_group,
            Some(ScenarioScratch { copy_from: None })
        );
        assert_eq!(
            case.actions,
            vec![
                ScenarioAction::AddToServerGroup {
                    group: "Member".to_owned()
                },
                ScenarioAction::SetClientPermission {
                    name: "i_client_talk_power".to_owned(),
                    value: 40,
                },
                ScenarioAction::SetGroupPermission {
                    name: "b_channel_create_temporary".to_owned(),
                    value: 1,
                },
            ]
        );
        assert_eq!(
            case.expect,
            Expect::Per(vec![
                ExpectedOutcome::Allowed,
                ExpectedOutcome::Any,
                ExpectedOutcome::Any,
            ])
        );

        // G4 numérico OFFLINE: `AddToServerGroup { group: "9" }` protegido
        // → rechazo que nombra el caso y el sgid.
        let config = GuardConfig {
            protected_server_groups: vec![9],
            ..GuardConfig::default()
        };
        let malo = ScenarioCase {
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
        let rechazo = validate_cases(&config, std::slice::from_ref(&malo)).expect_err("G4");
        assert_eq!(rechazo.code(), "G4");
        let msg = rechazo.tool_error().message().to_owned();
        assert!(msg.contains("grant-sa"), "nombra el caso: {msg}");
        assert!(msg.contains('9'), "nombra el sgid: {msg}");

        // Por NOMBRE pasa aquí (offline no hay listado): lo valida el
        // runner online antes de spawnear.
        let nombre = ScenarioCase {
            actions: vec![ScenarioAction::RemoveFromServerGroup {
                group: "Server Admin".to_owned(),
            }],
            ..malo.clone()
        };
        assert!(
            validate_cases(&config, std::slice::from_ref(&nombre)).is_ok(),
            "el nombre se valida ONLINE (runner), no offline"
        );

        // SetChannelGroup con id que coincide con un sgid protegido NO se
        // bloquea (G4 sólo cubre grupos de server; falso positivo).
        let chgrp = ScenarioCase {
            actions: vec![ScenarioAction::SetChannelGroup {
                group: "9".to_owned(),
                path: "Lobby".to_owned(),
            }],
            ..malo
        };
        assert!(validate_cases(&config, std::slice::from_ref(&chgrp)).is_ok());
    }

    /// Resultado sintético rápido (una fila DENIED con permiso).
    fn resultado(case: &str, pass: bool) -> ScenarioResult {
        ScenarioResult {
            case: case.to_owned(),
            rows: vec![ScenarioResultRow {
                action: format!("JoinChannel 'locked' ({case})"),
                expected: "DENIED".to_owned(),
                actual: "DENIED (i_channel_join_power): insufficient client permissions \
                         (error 2568)"
                    .to_owned(),
                perm: Some("i_channel_join_power".to_owned()),
                pass,
            }],
            pass,
        }
    }

    /// Ensamblado de la salida desde `ScenarioResult` sintéticos: conteos
    /// del summary, filas espejadas, tabla EN tal cual y reporte de
    /// limpieza con su forma completa.
    #[test]
    fn salida_ensamblada_desde_resultados_sinteticos() {
        let results = vec![resultado("guest", true), resultado("vip", false)];
        let out = probe_run_core(
            &results,
            None,
            CleanupReportOutput {
                swept: 2,
                errors: vec!["uid x: boom".to_owned()],
            },
        );
        assert_eq!(out.summary, "2 case(s): 1 passed, 1 failed");
        assert_eq!(out.results.len(), 2);
        assert_eq!(out.results[0].case, "guest");
        assert!(out.results[0].pass);
        assert_eq!(
            out.results[0].rows[0].perm.as_deref(),
            Some("i_channel_join_power")
        );
        assert_eq!(out.results[1].case, "vip");
        assert!(!out.results[1].pass);

        // La tabla pasa TAL CUAL (concatenación de render_table EN).
        let esperada: String = results.iter().map(|r| r.render_table()).collect();
        assert_eq!(out.rendered, esperada);
        assert!(out.rendered.contains("DENIED"), "{}", out.rendered);
        assert!(
            out.rendered.contains("i_channel_join_power"),
            "{}",
            out.rendered
        );

        // Forma del reporte de limpieza.
        assert_eq!(out.cleanup_report.swept, 2);
        assert_eq!(out.cleanup_report.errors, vec!["uid x: boom".to_owned()]);
    }

    /// La selección de idioma elige `render_table` vs `render_table_es`.
    #[test]
    fn lang_selecciona_render_table_o_render_table_es() {
        let results = vec![resultado("guest", true)];
        let en = probe_run_core(&results, Some(LangArg::En), CleanupReportOutput::default());
        assert_eq!(
            en.rendered,
            results.iter().map(|r| r.render_table()).collect::<String>()
        );
        assert!(
            en.rendered.contains("SUMMARY: case 'guest'"),
            "{}",
            en.rendered
        );

        let es = probe_run_core(&results, Some(LangArg::Es), CleanupReportOutput::default());
        assert_eq!(
            es.rendered,
            results
                .iter()
                .map(|r| r.render_table_es())
                .collect::<String>()
        );
        assert!(es.rendered.contains("caso 'guest'"), "{}", es.rendered);
        assert!(es.rendered.contains("RESUMEN"), "{}", es.rendered);
        assert!(es.rendered.contains("DENEGADO"), "{}", es.rendered);

        // Sin lang (default) == EN.
        let default = probe_run_core(&results, None, CleanupReportOutput::default());
        assert_eq!(default.rendered, en.rendered);
    }
}
