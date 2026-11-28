//! Escenarios de probes (tarea 4.3 del plan, cierra la FASE 4): un caso
//! [`ScenarioCase`] dice qué grupos recibe una probe, qué acciones intenta
//! con su conexión propia y qué se espera de cada una; [`run_case`] /
//! [`run_scenario`] los ejecutan y devuelven la tabla esperado-vs-real
//! ([`ScenarioResult`], serializable para la IA — D10). [`ScenarioCase`] es
//! la superficie JSON que Fase 5 expone como entrada de `probe_run`.
//!
//! # Reparto puro/impuro (patrón 4.2)
//!
//! * PURO (unit sin conexión): [`evaluate`] (veredictos + expectativas →
//!   [`ScenarioResult`]), [`action_summary`], [`expected_for`],
//!   [`matches_expectation`], [`channel_paths`], [`scenario_suffix`],
//!   [`actions_respect_test_prefix`] (G5 de los nombres del caso),
//!   [`setup_failure_result`] y el bilingüismo de
//!   [`ScenarioResult::render_table`] / [`render_table_es`].
//! * IMPURO: [`run_case`] compone spawn → asignación de grupos (G4) → grupo
//!   de canal opcional → [`ActionCtx`] (el caller de `run_action` es este
//!   módulo) → acciones en serie ([`run_action`], 4.2) → [`evaluate`] →
//!   [`Probe::cleanup`] SIEMPRE.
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
//! * Limpieza garantizada: la probe se limpia SIEMPRE (éxito, fila fallida
//!   por G4/G5/setup o error). Los canales que una acción `CreateChannel` crea
//!   se siguen AQUÍ con [`ProbeManager::track_channel`] (este módulo es el
//!   caller de 4.2 y el tracking es parte de sus deberes documentados) para
//!   que el cleanup los borre hijos primero.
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

use crate::api::{ApiError, ServerApi};
use crate::catalog::{Catalog, CatalogView};
use crate::guards::{GuardConfig, GuardedApi};
use crate::model::Channel;
use crate::probe::actions::{ActionCtx, ProbeAction, ProbeOutcome, max_group_perm, run_action};
use crate::probe::manager::{Probe, ProbeManager};
use crate::resolve::{ChannelRef, resolve_channel};

use super::ProbeError;

/// Máximo de caracteres del SUFIJO de nickname de un caso (el formato D9
/// `"{prefix} (TESTER-{suffix})"` debe caber en 30 con cualquier prefijo).
const MAX_SUFFIX_CHARS: usize = 12;

// ---------------------------------------------------------------- casos ----

/// Un caso de prueba: qué grupos tiene la probe, qué acciones intenta, qué
/// se espera. Serializable: es la entrada de `probe_run` (Fase 5).
///
/// Los grupos y canales citados DEBEN existir: quien llama los crea ANTES
/// (el escenario no crea entidades, ver la doc del módulo).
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
    /// Acciones que la probe intenta EN SERIE con su conexión propia.
    pub actions: Vec<ScenarioAction>,
    /// Expectativa por acción (misma longitud que `actions`, o una sola que
    /// aplica a todas).
    pub expect: Expect,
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

/// Corre UN caso con una probe NUEVA y devuelve la tabla. El caller creó
/// antes los grupos/canales que el caso cita; la probe se limpia al final
/// SIEMPRE (éxito o fallo).
///
/// Antes de spawnear valida el G5 de los nombres ([`actions_respect_test_prefix`]
/// con la config del admin): un caso con un `CreateChannel` sin prefijo en
/// modo test devuelve UNA fila `"(setup)"` fallida y NUNCA conecta una probe.
///
/// # Errors
/// Solo [`ProbeManager::spawn`] falla → `Err` (nada que limpiar). Todo lo
/// que falla DESPUÉS del spawn queda como fila fallida del
/// [`ScenarioResult`] (G4 incluido; ver la doc del módulo).
pub async fn run_case<T: ServerApi + 'static>(
    manager: &ProbeManager<T>,
    api: &GuardedApi<T>,
    case: &ScenarioCase,
    view: &CatalogView,
) -> Result<ScenarioResult, ProbeError> {
    // G5 ANTES del spawn (nada que limpiar): en modo test, todo nombre de
    // CreateChannel del caso debe llevar el prefijo. Igual que el G4 de los
    // grupos: UNA fila fallida "(setup)", NO un Err.
    if let Err(cause) = actions_respect_test_prefix(api.config(), &case.actions) {
        return Ok(setup_failure_result(
            &case.name,
            "validate action names (G5)",
            &cause,
        ));
    }
    let probe = manager.spawn(&scenario_suffix(&case.name)).await?;
    let result = run_spawned(manager, api, case, view, &probe).await;
    // Limpieza garantizada (éxito o fallo). Un fallo REAL de cleanup deja la
    // entrada en registro/archivo para sweep_orphans (4.1) y se reporta:
    // jamás se traga en silencio.
    if let Err(cause) = probe.cleanup().await {
        tracing::error!(
            case = %case.name,
            cause = %cause,
            "cleanup del probe del escenario falló; la entrada queda para sweep_orphans"
        );
    }
    Ok(result)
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

/// Cuerpo de [`run_case`] con la probe YA en pie (todo lo que falla aquí
/// queda en el [`ScenarioResult`]; run_case limpia al salir).
async fn run_spawned<T: ServerApi + 'static>(
    manager: &ProbeManager<T>,
    api: &GuardedApi<T>,
    case: &ScenarioCase,
    view: &CatalogView,
    probe: &Probe,
) -> ScenarioResult {
    // 1) Grupos de server (G4 dentro: un protegido → ProbeError::Guard4 con
    //    mensaje explicativo → UNA fila fallida, NO un Err; el probe se
    //    limpia igual en run_case).
    if let Err(cause) = probe.assign_groups(&case.as_server_groups).await {
        return setup_failure_result(&case.name, "assign server groups", &cause.to_string());
    }

    // 2) Grupo de canal opcional: ruta → cid con la admin, luego
    //    `setclientchannelgroup cgid= cid= cldbid=` (por cldbid, G4).
    if let Some((cgid, path)) = &case.as_channel_group {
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
            return setup_failure_result(&case.name, "assign channel group", &cause.to_string());
        }
    }

    // 3) ActionCtx (el caller de run_action eres TÚ: ids resueltos aquí).
    let ctx = match build_ctx(manager, api, probe).await {
        Ok(ctx) => ctx,
        Err(cause) => {
            return setup_failure_result(&case.name, "build action context", &cause.to_string());
        }
    };

    // 4) Acciones EN SERIE (la conexión del probe es serie, D8). run_action
    //    NUNCA falla: el Error del server es el veredicto. Un canal creado
    //    se sigue para el cleanup (deber documentado del caller de 4.2).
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

    // 5) Evaluación PURA: veredictos + expectativas → tabla.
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
///
/// # Errors
/// [`ApiError`] de las lecturas OBLIGATORIAS (`permission_list`, `channels`).
async fn build_ctx<T: ServerApi + 'static>(
    manager: &ProbeManager<T>,
    api: &GuardedApi<T>,
    probe: &Probe,
) -> Result<ActionCtx, ApiError> {
    let mut perm_names = HashMap::new();
    for p in api.permission_list().await? {
        perm_names.insert(p.id, Catalog::normalize(&p.name));
    }
    let channels = api.channels().await?;
    let channel_ids = channel_paths(&channels);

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
    })
}

// ------------------------------------------------- partes puras (unit) ----

/// Sufijo de nickname para un caso: `scn-<nombre saneado>` — solo
/// alfanuméricos ASCII y '-', sin `-` sobrantes en los bordes, recortado a
/// [`MAX_SUFFIX_CHARS`] caracteres (todo ASCII: el corte no parte UTF-8).
/// Vacío tras sanear → `scn-case`.
#[must_use]
pub fn scenario_suffix(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        return "scn-case".to_owned();
    }
    let mut suffix = format!("scn-{trimmed}");
    suffix.truncate(MAX_SUFFIX_CHARS);
    suffix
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
    use crate::probe::state::test_util::TempDir;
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
        assert_eq!(v["expect"][1], "allowed", "ExpectedOutcome es lowercase");
        let back: ScenarioCase = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back, case);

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
}
