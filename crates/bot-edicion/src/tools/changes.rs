//! Herramientas de cambios (tarea 5.3): `channel_*`, `group_*`,
//! `channel_group_assign`, `perm_set`/`perm_remove`, `token_*` y
//! `server_edit`.
//!
//! # Ejecución inmediata (lo que sustituye al flujo de confirmación §4)
//!
//! * Operación SEGURA → ejecución directa vía [`ToolCtx::connected`] →
//!   `api()` ([`GuardedApi`]: G1–G5 SIEMPRE activos, D11 — estas tools
//!   nunca sostienen un handle crudo ni los saltan).
//! * Operación DESTRUCTIVA → EJECUCIÓN INMEDIATA, sin token de
//!   confirmación (el flujo dry-run → token → `plan_apply` se retiró).
//!   Conjunto destructivo: `channel_delete`, `group_delete`,
//!   `group_remove_client`, `perm_remove`, `token_delete` y TODA llamada
//!   a `server_edit` (`virtualserver_password`/`virtualserver_max_clients`
//!   son vectores de bloqueo igual que el security level). La red de
//!   seguridad es el PRE-SNAPSHOT AUTOMÁTICO: [`execute_op`] captura el
//!   estado y escribe `auto-<unix-millis>-<seq>.json` en el directorio de
//!   snapshots del perfil ANTES de ejecutar nada (mismo contrato que el
//!   [`Executor`] de bed-core: si la captura o la escritura fallan, la op
//!   NO se toca). `dry_run=true` devuelve sólo el preview (cero efectos,
//!   cero snapshots). Los nombres llevan un `seq` por proceso
//!   (`auto-<unix-millis>-<seq>.json`, MINOR-4): dos destructivas
//!   concurrentes jamás comparten pre-snapshot.
//!
//! ## El motor común (una sola ruta por op destructiva)
//!
//! 1. resuelve la entidad (resolve.rs; desconocido/ambiguo → [`ToolError`]
//!    visible con candidatos — el error de resolve ya los lista);
//! 2. reúne un PREVIEW con lecturas (hijos/ocupantes del canal, miembros y
//!    permisos del grupo, valores actuales de los permisos a quitar, grupo
//!    destino del token, valor viejo por clave de `server_edit`) — SIN
//!    efectos secundarios;
//! 3. construye un [`PendingOp`] con la operación COMPLETA resuelta (ids,
//!    permisos, props) para ejecutar SIN re-resolver nombres;
//! 4. `dry_run=true` → devuelve el preview tal cual;
//! 5. `dry_run=false` → [`execute_op`]: pre-snapshot automático → UNA
//!    llamada guardada (o el [`Executor`] para las ops multi-paso de 5.5);
//!    si un guard bloquea ([`bed_conn::error::TsError::Blocked`]) NADA
//!    llegó al servidor (los guards son pre-flight) y el pre-snapshot
//!    recién escrito se RETIRA: error visible, estado intacto, sin
//!    snapshot. EXCEPCIÓN `token_delete` (hallazgo de fidelidad §1.5 de
//!    `docs/perf/v2/fidelidad.md`): los snapshots NO capturan privilege
//!    keys — el fichero no protegería nada y la nota mentiría — así que NO
//!    se escribe pre-snapshot NINGUNO (`auto_snapshot` = `null`) y la nota
//!    ([`EXECUTED_NOTE_TOKEN_DELETE`]) avisa de que la op es IRREVERSIBLE;
//! 6. audita ok/fail (`AuditLog` de bed-core, que redacta tokens/
//!    contraseñas por tipo);
//! 7. devuelve `{preview, executed, result, auto_snapshot, note}`.
//!
//! `perm_set` NO es destructiva aquí: valida contra el catálogo y aplica
//! TODAS las entradas directamente (cualquier cantidad — sin umbral), con
//! auditoría; la API manda el lote en un solo comando con `|`.
//!
//! # Fase 5 §A — pre-snapshot PARCIAL (`BOT_EDICION_PRESNAPSHOT`)
//!
//! Env `BOT_EDICION_PRESNAPSHOT=full|minimal` (default `full` = captura
//! del servidor ENTERO, el comportamiento histórico). En `minimal`, cada
//! op SIMPLE destructiva captura SOLO su rebanada
//! ([`PendingOp::capture_scope`] → [`capture_scoped`]: 1-4 comandos en vez
//! de O(entidades)); el nombre del fichero sigue siendo
//! `auto-<unix-millis>-<seq>.json` y [`snapshot_restore`] de un parcial
//! restaura SOLO esa rebanada ([`restore_target`] levanta la rebanada
//! sobre el estado vivo). Sólo el valor exacto `minimal` (recortado)
//! activa el modo; cualquier otro valor (o ausente) es `full` (fail-safe).
//!
//! El modo `minimal` NO aplica a: `snapshot_create` (captura manual,
//! siempre full), `snapshot_restore`/`template_apply` (planes multi-paso:
//! su pre-snapshot lo escribe el [`Executor`] de bed-core, SIEMPRE full —
//! ver el doc de [`crate::tools::security`]).
//!
//! # Extensión 5.5 (multi-paso, ADITIVA sobre 5.3)
//!
//! Las tools de seguridad (`snapshot_restore`/`template_apply`) construyen
//! planes MULTI-PASO de bed-core (3.3/3.7) como [`PendingOp::Plan`] y los
//! ejecutan con el [`bed_core::executor::Executor`], que captura su propio
//! pre-snapshot automático ANTES de ejecutar nada; los guards estáticos
//! (G1–G5) los superficia el PLANNER en la CONSTRUCCIÓN del plan — ANTES
//! de ejecutar o de escribir pre-snapshot alguno (ver
//! `tools/security.rs`).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use bed_conn::error::TsError;
use bed_core::api::{ApiError, ServerApi, TokenEntry};
use bed_core::audit::{AuditEvent, AuditOutcome, now_unix};
use bed_core::catalog::{Catalog, CatalogView};
use bed_core::executor::Executor;
use bed_core::guards::GuardedApi;
use bed_core::model::{Channel, ChannelProps, Group, GroupKind, PermEntry, PermTarget, PermValue};
use bed_core::planner::ChangePlan;
use bed_core::resolve::{
    ChannelRef, ClientLookup, GroupRef, ResolveError, resolve_channel, resolve_client,
    resolve_group,
};
use bed_core::snapshot::{CaptureScope, SnapshotSource, capture, capture_scoped};
use bed_core::validate::{InvalidInput, Validator};

use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars::{self, JsonSchema};
use rmcp::{Json, tool, tool_router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::data;
use crate::server::{BotServer, ConnectedProfile};
use crate::tools::lenient::{lenient_bool, lenient_i64, lenient_opt_bool, lenient_opt_i64};
use crate::tools::security::atomic_write;
use crate::tools::{ToolCtx, ToolError};

// ---------------------------------------------------------------------------
// Constantes del flujo de ejecución inmediata
// ---------------------------------------------------------------------------

/// Nota bilingüe cuando una destructiva SE ejecutó (éxito).
pub(crate) const EXECUTED_NOTE: &str = "DESTRUCTIVE operation EXECUTED immediately (no \
     confirmation token): the automatic pre-snapshot in 'auto_snapshot' was written BEFORE \
     anything ran — snapshot_restore is the way back. / Español: operación DESTRUCTIVA \
     ejecutada YA (sin token de confirmación): el pre-snapshot automático de 'auto_snapshot' \
     se escribió ANTES de tocar nada — snapshot_restore es el camino de vuelta.";

/// Nota bilingüe del dry-run (nada ejecutado, nada escrito).
pub(crate) const DRY_RUN_NOTE: &str = "DRY-RUN: NOTHING was executed and NO snapshot was \
     written; 'preview' shows what the operation would do. Call again with dry_run=false to \
     execute for real. / Español: DRY-RUN: no se ejecutó nada ni se escribió snapshot; \
     'preview' muestra lo que haría la operación. Llama de nuevo con dry_run=false para \
     ejecutarla de verdad.";

/// Nota bilingüe cuando `token_delete` SE ejecutó (hallazgo de fidelidad
/// §1.5): la op es IRREVERSIBLE — los snapshots NO capturan privilege keys
/// (no se escribe pre-snapshot: `auto_snapshot` es `null`) y el VALOR de la
/// key lo genera el servidor (`token_create` acuña una key NUEVA con OTRO
/// valor; la borrada no se puede recrear). NO hay camino de vuelta.
pub(crate) const EXECUTED_NOTE_TOKEN_DELETE: &str = "DESTRUCTIVE operation EXECUTED \
     immediately and IRREVERSIBLE: privilege keys are NOT captured by snapshots (no \
     pre-snapshot was written; 'auto_snapshot' is null) and the token VALUE is \
     server-generated — token_create can only mint a NEW key with a DIFFERENT value, \
     the deleted one cannot be recreated. There is NO way back. / Español: operación \
     DESTRUCTIVA ejecutada YA e IRREVERSIBLE: los snapshots NO capturan privilege \
     keys (no se escribió pre-snapshot; 'auto_snapshot' es null) y el VALOR de la \
     key lo genera el servidor — token_create sólo puede acuñar una key NUEVA con \
     OTRO valor; la borrada no se puede recrear. NO hay camino de vuelta.";

/// Advertencia específica de `token_delete` (preview y campo `warning` de la
/// salida): la key no se puede recuperar.
pub(crate) const TOKEN_DELETE_WARNING: &str = "IRREVERSIBLE: deleting a privilege key \
     cannot be undone — snapshots do NOT capture keys and the token value is \
     server-generated (a new token_create mints a DIFFERENT value). / Español: \
     IRREVERSIBLE: borrar una privilege key no se puede deshacer — los snapshots NO \
     capturan keys y el valor del token lo genera el servidor (un token_create nuevo \
     acuña OTRO valor).";

// ---------------------------------------------------------------------------
// PendingOp: la operación resuelta completa
// ---------------------------------------------------------------------------

/// Una operación destructiva RESUELTA (ids, permisos y props concretos),
/// lista para ejecutarse en [`execute_op`] SIN re-resolver nombres.
///
/// `Serialize`/`Deserialize` deterministas (BTreeMap ordena claves; los
/// `Vec` conservan el orden de emisión).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PendingOp {
    /// `channel_delete`: canal resuelto + force.
    ChannelDelete { cid: u32, name: String, force: bool },
    /// `group_delete`: grupo resuelto + force.
    GroupDelete {
        kind: GroupKind,
        id: u32,
        name: String,
        force: bool,
    },
    /// `group_remove_client`: grupo + cliente resueltos.
    GroupRemoveClient {
        sgid: u32,
        group_name: String,
        cldbid: u32,
        nickname: String,
    },
    /// `perm_remove`: destino + nombres (ya validados/normalizados).
    PermRemove {
        target: PermTarget,
        names: Vec<String>,
    },
    /// `token_delete`: valor del token + su destino.
    TokenDelete {
        token: String,
        kind: GroupKind,
        group_id: u32,
        description: String,
    },
    /// `server_edit`: claves ya validadas + valores.
    ServerEdit { props: BTreeMap<String, String> },
    /// Plan MULTI-PASO (5.5: `snapshot_restore`/`template_apply`): lo ejecuta
    /// [`Executor::apply`] dentro de [`execute_op`], con pre-snapshot
    /// automático en el directorio de snapshots del perfil. `ChangePlan` es
    /// `Serialize`/`Deserialize` determinista y cubre TODO el contenido del
    /// plan (pasos, avisos y el `plan_hash` propio de bed-core).
    Plan {
        /// El plan construido por el planner/ las plantillas (3.3/3.7).
        plan: ChangePlan,
    },
}

impl PendingOp {
    /// EN: the pre-snapshot slice of this operation (performance plan
    /// Phase 5 §A): what `write_auto_snapshot` captures when
    /// `BOT_EDICION_PRESNAPSHOT=minimal`. The multi-step `Plan` variant
    /// reports [`CaptureScope::Full`] — the bed-core [`Executor`] always
    /// captures FULL for restore/template plans and never reaches
    /// `write_auto_snapshot` (dispatched earlier in [`execute_op`]).
    /// `TokenDelete` maps to [`CaptureScope::TokenDelete`] but NEVER
    /// reaches `write_auto_snapshot` (skipped there: snapshots do not
    /// capture privilege keys, so no pre-snapshot is written at all).
    /// ES: la rebanada de pre-snapshot de esta op (plan de rendimiento
    /// Fase 5 §A): lo que captura `write_auto_snapshot` con
    /// `BOT_EDICION_PRESNAPSHOT=minimal`. La variante multi-paso `Plan`
    /// devuelve [`CaptureScope::Full`] — el [`Executor`] de bed-core
    /// captura SIEMPRE full para restore/plantillas y jamás llega a
    /// `write_auto_snapshot` (se despacha antes en [`execute_op`]).
    /// `TokenDelete` mapea a [`CaptureScope::TokenDelete`] pero JAMÁS
    /// llega a `write_auto_snapshot` (se salta allí: los snapshots no
    /// capturan privilege keys, así que no se escribe pre-snapshot
    /// alguno).
    pub fn capture_scope(&self) -> CaptureScope {
        match self {
            PendingOp::ChannelDelete { cid, .. } => CaptureScope::ChannelDelete { cid: *cid },
            PendingOp::GroupDelete { kind, id, name, .. } => CaptureScope::GroupDelete {
                kind: *kind,
                id: *id,
                name: name.clone(),
            },
            PendingOp::GroupRemoveClient {
                sgid, group_name, ..
            } => CaptureScope::GroupRemoveClient {
                sgid: *sgid,
                name: group_name.clone(),
            },
            PendingOp::PermRemove { target, names } => CaptureScope::PermRemove {
                target: target.clone(),
                names: names.clone(),
            },
            PendingOp::TokenDelete { .. } => CaptureScope::TokenDelete,
            PendingOp::ServerEdit { .. } => CaptureScope::ServerEdit,
            PendingOp::Plan { .. } => CaptureScope::Full,
        }
    }
}

/// Instante unix en milisegundos (nombres de fichero de snapshot).
fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Secuencia POR PROCESO de los nombres de snapshot (MINOR-4, TOCTOU del
/// review): dos capturas en el MISMO milisegundo reciben `seq` distintos y
/// jamás comparten nombre, aunque el `exists()` de abajo vea el mismo
/// directorio (la unicidad ya no depende de ese chequeo ni del rename).
static SNAPSHOT_SEQ: AtomicU64 = AtomicU64::new(0);

/// Ruta de snapshot SIN colisión en `dir`:
/// `<prefijo><unix-millis>-<seq>.json` con `seq` POR PROCESO
/// ([`SNAPSHOT_SEQ`], MINOR-4) — dos destructivas concurrentes (o tests
/// rápidos) en el mismo milisegundo nunca se pisan: el SEGUNDO rename
/// atómico ya no puede sobrescribir el primer pre-snapshot. El chequeo
/// `exists()` queda sólo como cinturón ante un nombre heredado de un run
/// anterior; el orden cronológico lo sigue dando el millis del nombre (ver
/// `millis_of_name` en `tools/security.rs`, que ignora el `-<seq>`).
pub(crate) fn fresh_snapshot_path(dir: &Path, prefix: &str) -> PathBuf {
    let millis = unix_millis();
    loop {
        let seq = SNAPSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{prefix}{millis}-{seq}.json"));
        if !path.exists() {
            return path;
        }
    }
}

// ---------------------------------------------------------------------------
// Motor de ejecución: pre-snapshot automático + ejecución guardada
// ---------------------------------------------------------------------------

/// Env del modo de pre-snapshot de las ops SIMPLES destructivas (Fase 5 §A):
/// `BOT_EDICION_PRESNAPSHOT=full|minimal`, default `full` (comportamiento
/// histórico). Ver el doc del módulo para qué NO cubre el modo minimal.
const PRESNAPSHOT_ENV: &str = "BOT_EDICION_PRESNAPSHOT";

/// Modo de pre-snapshot de las ops SIMPLES destructivas (Fase 5 §A).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum PreSnapshotMode {
    /// Servidor ENTERO (comportamiento histórico; default).
    #[default]
    Full,
    /// Sólo la rebanada de la op ([`PendingOp::capture_scope`] →
    /// [`capture_scoped`]).
    Minimal,
}

/// Variante PURA de [`presnapshot_mode`] (unit-testeable sin carreras de
/// env, patrón de `test_mode_enabled_from`): SOLO el valor exacto
/// `minimal` (tras recortar espacios) activa el modo parcial; ausente,
/// vacío, `full` o CUALQUIER OTRA grafía → `Full` (fail-safe: una env mal
/// escrita nunca cambia el comportamiento por sorpresa).
fn presnapshot_mode_from(env_value: Option<&str>) -> PreSnapshotMode {
    match env_value.map(str::trim) {
        Some("minimal") => PreSnapshotMode::Minimal,
        _ => PreSnapshotMode::Full,
    }
}

/// Modo de pre-snapshot según `BOT_EDICION_PRESNAPSHOT` (default `Full`).
fn presnapshot_mode() -> PreSnapshotMode {
    presnapshot_mode_from(std::env::var(PRESNAPSHOT_ENV).ok().as_deref())
}

/// Resultado de ejecutar un [`PendingOp`] (motor de las destructivas).
#[derive(Debug, Clone)]
pub struct OpExecution {
    /// Resultado específico de la op (JSON: ids, nombres, conteos, …).
    pub result: Value,
    /// Nombre del pre-snapshot automático
    /// (`auto-<unix-millis>-<seq>.json`, MINOR-4)
    /// escrito ANTES de ejecutar, si se escribió.
    pub auto_snapshot: Option<String>,
}

/// Captura el estado y escribe el pre-snapshot automático
/// `auto-<unix-millis>-<seq>.json` en `snapshots_dir` (escritura ATÓMICA).
///
/// Mismo contrato que el [`Executor`] de bed-core: si la captura o la
/// escritura fallan, la destructiva NO se toca (nunca se ejecuta nada sin
/// su backup). Devuelve el nombre del fichero escrito.
///
/// Fase 5 §A: con `BOT_EDICION_PRESNAPSHOT=minimal` captura SOLO la
/// rebanada de `op` ([`capture_scoped`], 1-4 comandos); el default (y
/// cualquier valor no reconocido) captura el servidor ENTERO
/// ([`capture`], comportamiento histórico). El nombre del fichero es el
/// mismo en ambos modos.
async fn write_auto_snapshot(
    api: &impl SnapshotSource,
    op: &PendingOp,
    snapshots_dir: &Path,
) -> Result<String, ApiError> {
    let snapshot = match presnapshot_mode() {
        PreSnapshotMode::Minimal => capture_scoped(api, &op.capture_scope()).await?,
        PreSnapshotMode::Full => capture(api).await?,
    };
    let text = snapshot.to_json().map_err(|error| {
        ApiError::Inconsistent(format!("serializing the pre-snapshot: {error}"))
    })?;
    let path = fresh_snapshot_path(snapshots_dir, "auto-");
    atomic_write(&path, text.as_bytes()).map_err(|error| {
        ApiError::InvalidInput(format!(
            "cannot write the pre-snapshot to {}: {error}",
            path.display()
        ))
    })?;
    Ok(path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default())
}

/// Nota de ejecución según la op: la general ([`EXECUTED_NOTE`], con el
/// pre-snapshot como camino de vuelta) para todas, salvo `token_delete`
/// ([`EXECUTED_NOTE_TOKEN_DELETE`]: IRREVERSIBLE, sin pre-snapshot —
/// hallazgo de fidelidad §1.5).
fn executed_note_for(op: &PendingOp) -> &'static str {
    if matches!(op, PendingOp::TokenDelete { .. }) {
        EXECUTED_NOTE_TOKEN_DELETE
    } else {
        EXECUTED_NOTE
    }
}

/// Ejecuta un [`PendingOp`] contra la API guardada (G1–G5 deciden),
/// escribiendo ANTES el pre-snapshot automático (la red de seguridad que
/// sustituye a los tokens de confirmación).
///
/// * [`PendingOp::Plan`]: el [`Executor`] de bed-core captura y escribe el
///   pre-snapshot él mismo (contrato 3.4: si la captura o la escritura
///   falla, el plan NO se toca) y ejecuta los pasos en orden.
/// * Ops simples: [`write_auto_snapshot`] captura y escribe, y luego UNA
///   llamada guardada ejecuta la op. Si un guard bloquea
///   ([`bed_conn::error::TsError::Blocked`]) NADA llegó al servidor (los
///   guards de [`GuardedApi`] son pre-flight: revisan ANTES de delegar),
///   así que el pre-snapshot recién escrito se RETIRA — error visible,
///   estado intacto, sin fichero. Cualquier OTRO error CONSERVA el
///   fichero: un lote de permisos a medias es posible y el pre-snapshot
///   es el camino de vuelta.
/// * [`PendingOp::TokenDelete`]: SIN pre-snapshot (hallazgo de fidelidad
///   §1.5: los snapshots no capturan privilege keys — el fichero no
///   protegería nada). La op es IRREVERSIBLE y la nota de la salida
///   ([`EXECUTED_NOTE_TOKEN_DELETE`]) lo dice; en el brazo Blocked no hay
///   fichero que retirar y el flujo sigue coherente.
pub async fn execute_op<T: SnapshotSource + Clone>(
    api: &GuardedApi<T>,
    op: &PendingOp,
    snapshots_dir: &Path,
) -> Result<OpExecution, ApiError> {
    if let PendingOp::Plan { plan } = op {
        // Ops multi-paso: el executor escribe SU pre-snapshot (3.4).
        return execute_plan_op(api, plan, snapshots_dir).await;
    }

    // Ops simples: pre-snapshot aquí + UNA llamada guardada. TokenDelete
    // no captura NADA (los snapshots no tienen sección de privilege keys:
    // escribir el fichero sería prometer un restore que no existe).
    let auto_snapshot = if matches!(op, PendingOp::TokenDelete { .. }) {
        None
    } else {
        Some(write_auto_snapshot(api, op, snapshots_dir).await?)
    };
    let executed: Result<Value, ApiError> = match op {
        PendingOp::ChannelDelete { cid, name, force } => api
            .delete_channel(*cid, *force)
            .await
            .map(|()| json!({ "deleted": true, "cid": cid, "name": name, "force": force })),
        PendingOp::GroupDelete {
            kind,
            id,
            name,
            force,
        } => api.delete_group(*kind, *id, *force).await.map(|()| {
            json!({
                "deleted": true, "kind": kind_label(*kind), "id": id,
                "name": name, "force": force,
            })
        }),
        PendingOp::GroupRemoveClient {
            sgid,
            group_name,
            cldbid,
            nickname,
        } => api
            .set_server_group_member(*sgid, *cldbid, false)
            .await
            .map(|()| {
                json!({
                    "removed": true, "sgid": sgid, "group": group_name,
                    "cldbid": cldbid, "client": nickname,
                })
            }),
        PendingOp::PermRemove { target, names } => api
            .remove_permissions(target, names)
            .await
            .map(|()| json!({ "target": target_summary(target), "removed": names.len() })),
        PendingOp::TokenDelete {
            token,
            kind,
            group_id,
            description,
        } => api.token_delete(token).await.map(|()| {
            json!({
                "deleted": true, "kind": kind_label(*kind),
                "group_id": group_id, "description": description,
            })
        }),
        PendingOp::ServerEdit { props } => api
            .server_edit(props)
            .await
            .map(|()| json!({ "edited": props.keys().cloned().collect::<Vec<_>>() })),
        // Despachado arriba con el Executor: imposible llegar aquí.
        PendingOp::Plan { .. } => unreachable!("multi-step ops run through the Executor"),
    };
    match executed {
        Ok(result) => Ok(OpExecution {
            result,
            auto_snapshot,
        }),
        Err(error @ ApiError::Server(TsError::Blocked { .. })) => {
            // Guard pre-flight: NADA llegó al servidor → retirar el
            // pre-snapshot (best-effort; sin efectos no hay nada que
            // respaldar). TokenDelete no escribió fichero: nada que retirar.
            if let Some(name) = &auto_snapshot {
                let _ = std::fs::remove_file(snapshots_dir.join(name));
            }
            Err(error)
        }
        // Otro error: el fichero se CONSERVA (posible estado parcial de un
        // lote; es el camino de vuelta — lo lista snapshot_list).
        Err(error) => Err(error),
    }
}

/// Ejecuta un [`PendingOp::Plan`] con el [`Executor`] de bed-core (3.4).
///
/// El executor toma DOS vistas del MISMO servidor (§4 del plan); como aquí
/// sólo llega la vista GUARDADA, se compone:
///
/// * `inner` = la propia [`GuardedApi`] en un `Arc`: SOLO captura el
///   pre-snapshot, y las lecturas de `GuardedApi` delegan directas
///   (los guards sólo interceptan escrituras), así que la captura es
///   idéntica a la de la vista cruda;
/// * `admin` = re-envoltura guardada con la MISMA configuración: TODA
///   escritura pasa G1–G5 por capa (decorador puro: `GuardedApi<GuardedApi<T>>`
///   es el patrón documentado en 2.6) — no hay forma de escribir sin guards.
///
/// El reporte ([`bed_core::executor::ApplyReport`]) se serializa como
/// resultado. Si un paso falló, el executor devuelve `Ok(report)` con
/// `failed: Some` (parada en el primer error, 3.4): aquí se convierte en
/// error visible con el paso fallido y los conteos — la run quedó PARCIAL
/// y el pre-snapshot YA ESCRITO es el camino de vuelta.
async fn execute_plan_op<T: SnapshotSource + Clone>(
    api: &GuardedApi<T>,
    plan: &ChangePlan,
    snapshots_dir: &Path,
) -> Result<OpExecution, ApiError> {
    let inner: Arc<GuardedApi<T>> = Arc::new(api.clone());
    let admin: Arc<GuardedApi<GuardedApi<T>>> =
        Arc::new(GuardedApi::new(api.clone(), api.config().clone()));
    let executor: Executor<GuardedApi<T>> = Executor::new(inner, admin);
    let snapshot_path = fresh_snapshot_path(snapshots_dir, "auto-");
    let report = executor.apply(plan, Some(&snapshot_path)).await?;
    let auto_snapshot = report.pre_snapshot.as_ref().map(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    if let Some(failed) = &report.failed {
        let total = report.applied.len() + report.pending.len() + 1;
        return Err(ApiError::Inconsistent(format!(
            "multi-step plan '{}' stopped at step #{} ({} {}): {}. {} of {} step(s) applied, \
             {} left pending — the server is in a PARTIAL state: the automatic pre-snapshot \
             '{}' is the way back (snapshot_restore), or capture a fresh snapshot \
             (snapshot_create) and re-plan",
            report.plan_id,
            failed.id,
            failed.op,
            failed.entity,
            failed.error,
            report.applied.len(),
            total,
            report.pending.len(),
            auto_snapshot.as_deref().unwrap_or("auto-?.json"),
        )));
    }
    let result = serde_json::to_value(&report).map_err(|error| {
        ApiError::InvalidInput(format!("serializing the apply report: {error}"))
    })?;
    Ok(OpExecution {
        result,
        auto_snapshot,
    })
}

// ---------------------------------------------------------------------------
// Argumentos y salidas (JSON Schema estricto, D10 bilingüe)
// ---------------------------------------------------------------------------

/// Kind de grupo como argumento (model.rs no deriva JsonSchema).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum GroupKindArg {
    /// Grupo de servidor (rangos).
    #[default]
    Server,
    /// Grupo de canal.
    Channel,
}

impl GroupKindArg {
    /// El tipo del modelo de dominio.
    #[must_use]
    pub fn to_core(self) -> GroupKind {
        match self {
            GroupKindArg::Server => GroupKind::Server,
            GroupKindArg::Channel => GroupKind::Channel,
        }
    }
}

/// Etiqueta corta de un `GroupKind` (salidas JSON).
fn kind_label(kind: GroupKind) -> &'static str {
    match kind {
        GroupKind::Server => "server",
        GroupKind::Channel => "channel",
    }
}

/// Destino de permisos (uno de los 5 niveles) con referencias id-o-nombre.
/// (LEGADO desde T2: ya no se publica en los esquemas de las tools; sigue
/// siendo el tipo interno de `resolve_target`/`resolve_perm_target`.)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PermTargetArg {
    /// Grupo de servidor: `{"server_group": {"group": "9" | "VIP"}}`.
    ServerGroup {
        /// sgid o nombre exacto del grupo.
        group: String,
    },
    /// Grupo de canal: `{"channel_group": {"group": "13" | "Operator"}}`.
    ChannelGroup {
        /// cgid o nombre exacto del grupo.
        group: String,
    },
    /// Canal: `{"channel": {"channel": "Lobby/Sub"}}`.
    Channel {
        /// cid o ruta del canal.
        channel: String,
    },
    /// Cliente: `{"client": {"client": "12" | "nickname" | "uid"}}`.
    Client {
        /// cldbid, uid base64 o nickname exacto.
        client: String,
    },
    /// Cliente-en-canal: `{"channel_client": {"channel": …, "client": …}}`.
    ChannelClient {
        /// cid o ruta del canal.
        channel: String,
        /// cldbid, uid o nickname exacto.
        client: String,
    },
}

/// Resumen del destino de permisos (salidas).
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PermTargetSummary {
    /// Nivel (`server_group`, `channel_group`, `channel`, `client`,
    /// `channel_client`).
    pub level: String,
    /// Id principal (sgid/cgid/cid/cldbid).
    pub id: u32,
    /// Id secundario para `channel_client` (cldbid).
    pub id2: Option<u32>,
}

fn target_summary(target: &PermTarget) -> PermTargetSummary {
    match *target {
        PermTarget::ServerGroup { sgid } => PermTargetSummary {
            level: "server_group".to_owned(),
            id: sgid,
            id2: None,
        },
        PermTarget::ChannelGroup { cgid } => PermTargetSummary {
            level: "channel_group".to_owned(),
            id: cgid,
            id2: None,
        },
        PermTarget::Channel { cid } => PermTargetSummary {
            level: "channel".to_owned(),
            id: cid,
            id2: None,
        },
        PermTarget::Client { cldbid } => PermTargetSummary {
            level: "client".to_owned(),
            id: cldbid,
            id2: None,
        },
        PermTarget::ChannelClient { cid, cldbid } => PermTargetSummary {
            level: "channel_client".to_owned(),
            id: cid,
            id2: Some(cldbid),
        },
    }
}

// ---------------------------------------------------------------------------
// Destino de permisos: FORMA PLANA + LEGADO (T2)
// ---------------------------------------------------------------------------

/// Nivel del destino de permisos para la FORMA PLANA (`target_type` + los
/// campos de ese nivel). La anidada LEGADO vive en [`PermTargetArg`]
/// (compatibilidad: sigue aceptándose, pero ya NO se publica en el esquema).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TargetType {
    /// EN: server group. ES: grupo de servidor.
    ServerGroup,
    /// EN: channel group. ES: grupo de canal.
    ChannelGroup,
    /// EN: channel. ES: canal.
    Channel,
    /// EN: client. ES: cliente.
    Client,
    /// EN: client inside a channel. ES: cliente dentro de un canal.
    ChannelClient,
}

impl TargetType {
    /// Nombre serde del nivel (para los mensajes de error).
    #[must_use]
    fn label(self) -> &'static str {
        match self {
            TargetType::ServerGroup => "server_group",
            TargetType::ChannelGroup => "channel_group",
            TargetType::Channel => "channel",
            TargetType::Client => "client",
            TargetType::ChannelClient => "channel_client",
        }
    }

    /// Ejemplo JSON CORRECTO del nivel (para los mensajes de error).
    #[must_use]
    fn example(self) -> &'static str {
        match self {
            TargetType::ServerGroup => r#"{"target_type": "server_group", "group": "VIP"}"#,
            TargetType::ChannelGroup => r#"{"target_type": "channel_group", "group": "Operator"}"#,
            TargetType::Channel => r#"{"target_type": "channel", "channel": "Lobby"}"#,
            TargetType::Client => r#"{"target_type": "client", "client": "12"}"#,
            TargetType::ChannelClient => {
                r#"{"target_type": "channel_client", "channel": "Lobby", "client": "12"}"#
            }
        }
    }
}

/// Ejemplos de las DOS formas válidas (plana y anidada legado), EN, para los
/// mensajes de error.
const TARGET_BOTH_EXAMPLES: &str = concat!(
    "flat example: {\"target_type\": \"server_group\", \"group\": \"VIP\"} · ",
    "nested legacy example: {\"target\": {\"server_group\": {\"group\": \"VIP\"}}}"
);

/// Lo mismo en español.
const TARGET_BOTH_EXAMPLES_ES: &str = concat!(
    "ejemplo plano: {\"target_type\": \"server_group\", \"group\": \"VIP\"} · ",
    "ejemplo legado anidado: {\"target\": {\"server_group\": {\"group\": \"VIP\"}}}"
);

/// Resuelve el DESTINO de permisos (los 5 niveles) de `perm_set`,
/// `perm_remove` y `perm_list` (T2): acepta la FORMA PLANA (`target_type` +
/// los campos de ese nivel) o la LEGADO anidada (`target`; compatibilidad),
/// JAMÁS ambas a la vez. Todos los fallos son [`ToolError`] visibles
/// (resultado de tool `is_error`, nunca error JSON-RPC opaco) con ejemplos
/// JSON correctos para que el modelo se autocorrija.
pub(crate) fn resolve_target(
    target_type: Option<TargetType>,
    group: Option<&str>,
    channel: Option<&str>,
    client: Option<&str>,
    legacy: Option<&Value>,
) -> Result<PermTargetArg, ToolError> {
    let flat_present =
        target_type.is_some() || group.is_some() || channel.is_some() || client.is_some();
    match (legacy, flat_present) {
        // Mezcla: la ambigüedad es la única forma de tocar el destino
        // equivocado → error con AMBOS ejemplos.
        (Some(_), true) => Err(ToolError::new(format!(
            "do not mix the flat form (target_type/group/channel/client) with the legacy \
             nested 'target': send ONE of the two. {TARGET_BOTH_EXAMPLES} / Spanish: no \
             mezcles la forma plana (target_type/group/channel/client) con el 'target' \
             anidado legado: manda UNA de las dos. {TARGET_BOTH_EXAMPLES_ES}"
        ))),
        // Sólo legado: objeto anidado, string con JSON dentro o la forma
        // antigua de perm_list ({"type": …}).
        (Some(legacy), false) => legacy_target_arg(legacy),
        // Sólo plana.
        (None, true) => {
            let Some(target_type) = target_type else {
                return Err(ToolError::new(format!(
                    "missing 'target_type': the flat form needs target_type plus the \
                     fields of that level. Example: {} / Spanish: falta 'target_type': \
                     la forma plana necesita target_type más los campos de ese nivel. \
                     Ejemplo: {}",
                    TargetType::Channel.example(),
                    TargetType::Channel.example(),
                )));
            };
            flat_target_arg(target_type, group, channel, client)
        }
        // Nada → error con el ejemplo plano.
        (None, false) => Err(ToolError::new(format!(
            "missing the permission target: {TARGET_BOTH_EXAMPLES} / Spanish: falta el \
             destino de los permisos: {TARGET_BOTH_EXAMPLES_ES}"
        ))),
    }
}

/// Construye el destino desde la FORMA PLANA, exigiendo los campos del
/// nivel elegido: falta uno → error que LO NOMBRA, con ejemplo correcto.
fn flat_target_arg(
    target_type: TargetType,
    group: Option<&str>,
    channel: Option<&str>,
    client: Option<&str>,
) -> Result<PermTargetArg, ToolError> {
    let required = |present: bool, name: &'static str| (!present).then_some(name);
    let missing: Vec<&str> = match target_type {
        TargetType::ServerGroup | TargetType::ChannelGroup => {
            required(group.is_some(), "group").into_iter().collect()
        }
        TargetType::Channel => required(channel.is_some(), "channel").into_iter().collect(),
        TargetType::Client => required(client.is_some(), "client").into_iter().collect(),
        TargetType::ChannelClient => [
            required(channel.is_some(), "channel"),
            required(client.is_some(), "client"),
        ]
        .into_iter()
        .flatten()
        .collect(),
    };
    if !missing.is_empty() {
        let (fields_en, fields_es) = match missing.as_slice() {
            [one] => (format!("the field '{one}'"), format!("el campo '{one}'")),
            _ => (
                format!(
                    "the fields {}",
                    missing
                        .iter()
                        .map(|m| format!("'{m}'"))
                        .collect::<Vec<_>>()
                        .join(" and ")
                ),
                format!(
                    "los campos {}",
                    missing
                        .iter()
                        .map(|m| format!("'{m}'"))
                        .collect::<Vec<_>>()
                        .join(" y ")
                ),
            ),
        };
        return Err(ToolError::new(format!(
            "target_type {} requires {}: {} / Spanish: target_type {} exige {}: {}",
            target_type.label(),
            fields_en,
            target_type.example(),
            target_type.label(),
            fields_es,
            target_type.example(),
        )));
    }
    Ok(match target_type {
        TargetType::ServerGroup => PermTargetArg::ServerGroup {
            group: group.expect("'group' verificado arriba").to_owned(),
        },
        TargetType::ChannelGroup => PermTargetArg::ChannelGroup {
            group: group.expect("'group' verificado arriba").to_owned(),
        },
        TargetType::Channel => PermTargetArg::Channel {
            channel: channel.expect("'channel' verificado arriba").to_owned(),
        },
        TargetType::Client => PermTargetArg::Client {
            client: client.expect("'client' verificado arriba").to_owned(),
        },
        TargetType::ChannelClient => PermTargetArg::ChannelClient {
            channel: channel.expect("'channel' verificado arriba").to_owned(),
            client: client.expect("'client' verificado arriba").to_owned(),
        },
    })
}

/// Destino LEGADO: objeto anidado `{"server_group": {"group": "VIP"}}`, un
/// STRING con ese JSON dentro (los clientes a veces serializan dos veces) o
/// la forma antigua de `perm_list` (`{"type": "server_group", …}`).
fn legacy_target_arg(value: &Value) -> Result<PermTargetArg, ToolError> {
    let candidate = match value {
        Value::String(raw) => serde_json::from_str::<Value>(raw).map_err(|error| {
            ToolError::new(format!(
                "'target' is a string but not valid JSON: {error}. {TARGET_BOTH_EXAMPLES} \
                 / Spanish: 'target' llegó como cadena pero no es JSON válido: {error}. \
                 {TARGET_BOTH_EXAMPLES_ES}"
            ))
        })?,
        other => other.clone(),
    };
    // 1) Forma anidada canónica (externally tagged, como `PermTargetArg`).
    if let Ok(arg) = serde_json::from_value::<PermTargetArg>(candidate.clone()) {
        return Ok(arg);
    }
    // 2) Forma antigua de `perm_list` (internally tagged): {"type": …, …}.
    if let Some(untagged) = untag_by_type(&candidate)
        && let Ok(arg) = serde_json::from_value::<PermTargetArg>(untagged)
    {
        return Ok(arg);
    }
    // 3) Nada encaja: error que enseña las claves válidas Y las DOS formas
    //    (plana y anidada) — el fallo plausible es una IA que anida la
    //    forma plana dentro de `target` (0.2.1).
    Err(ToolError::new(format!(
        "'target' does not match any permission-target shape: the 5 valid keys are \
         \"server_group\", \"channel_group\", \"channel\", \"client\", \"channel_client\"; \
         nested example: {{\"client\": {{\"client\": \"12\"}}}}. {TARGET_BOTH_EXAMPLES} \
         / Spanish: 'target' no encaja con ninguna forma de destino de permisos: las 5 \
         claves válidas son \"server_group\", \"channel_group\", \"channel\", \"client\", \
         \"channel_client\"; ejemplo anidado: {{\"client\": {{\"client\": \"12\"}}}}. \
         {TARGET_BOTH_EXAMPLES_ES}"
    )))
}

/// Convierte `{"type": "channel", "channel": "Lobby"}` (forma antigua de
/// `perm_list`) en la anidada `{"channel": "Lobby"}`; `None` si no hay una
/// clave "type" con texto.
fn untag_by_type(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let type_ = object.get("type")?.as_str()?.to_owned();
    let mut rest = serde_json::Map::new();
    for (key, inner) in object {
        if key != "type" {
            rest.insert(key.clone(), inner.clone());
        }
    }
    Some(json!({ type_: Value::Object(rest) }))
}

// ---- channel_create ----

/// `channel_create`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ChannelCreateArgs {
    /// Nombre del canal (1..=40 chars).
    pub name: String,
    /// Padre: cid o ruta `Padre/Hijo` (ausente = raíz).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Topic del canal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Descripción del canal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Contraseña (solo escritura; nunca se lee de vuelta).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// `true` = canal permanente (exige `b_channel_create_permanent`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub permanent: Option<bool>,
    /// Máx. clientes (−1 = ilimitado).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_i64"
    )]
    pub max_clients: Option<i64>,
    /// Códec (`OpusVoice`, `OpusMusic`, … — ver catálogo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    /// Calidad de códec (0..=10).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_i64"
    )]
    pub codec_quality: Option<i64>,
}

/// Salida de `channel_create`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ChannelCreateOutput {
    /// cid del canal creado.
    pub cid: u32,
    /// Ruta completa (`Padre/Hijo/…/Nuevo`).
    pub path: String,
}

// ---- channel_edit ----

/// `channel_edit` (los campos de solo lectura se aceptan para RECHAZARLOS
/// con la nota G1 de `Validator::channel_props`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ChannelEditArgs {
    /// Canal: cid o ruta.
    pub channel: String,
    /// Nuevo nombre (renombrar).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Topic nuevo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Descripción nueva.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Contraseña nueva.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// `true` = hacer permanente.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub permanent: Option<bool>,
    /// Máx. clientes (−1 = ilimitado).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_i64"
    )]
    pub max_clients: Option<i64>,
    /// Códec nuevo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    /// Calidad de códec (0..=10).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_i64"
    )]
    pub codec_quality: Option<i64>,
    /// SOLO LECTURA (rechazado por el validador).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub password_set: Option<bool>,
    /// SOLO LECTURA, G1 (rechazado por el validador).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub flag_default: Option<bool>,
}

/// Salida de `channel_edit`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ChannelEditOutput {
    /// cid editado.
    pub cid: u32,
    /// Ruta tras la edición (el nombre puede haber cambiado).
    pub path: String,
}

// ---- channel_move ----

/// `channel_move`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ChannelMoveArgs {
    /// Canal a mover: cid o ruta.
    pub channel: String,
    /// Nuevo padre (cid o ruta); ausente = conservar el actual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_parent: Option<String>,
    /// `true` = mover a la raíz (exclusivo con `new_parent`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_root: Option<bool>,
    /// Posición entre hermanos (orden del protocolo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<u64>,
}

/// Salida de `channel_move`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ChannelMoveOutput {
    /// cid movido.
    pub cid: u32,
    /// Padre resultante (`null` = raíz).
    pub parent: Option<u32>,
    /// Orden resultante.
    pub order: Option<u64>,
}

// ---- group_* ----

/// `group_create`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct GroupCreateArgs {
    /// `server` o `channel`.
    pub kind: GroupKindArg,
    /// Nombre del grupo nuevo.
    pub name: String,
    /// Grupo origen a COPIAR (permisos incluidos): id o nombre. Copiar un
    /// grupo PROTEGIDO lo bloquea G2 en la ejecución (se superficia).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_from: Option<String>,
    /// `type_`: 0 plantilla · 1 normal · 2 query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_: Option<u32>,
}

/// Salida de `group_create`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct GroupCreateOutput {
    /// Id del grupo creado.
    pub id: u32,
    /// Kind (`server` / `channel`).
    pub kind: String,
    /// Nombre del grupo creado.
    pub name: String,
    /// Origen de la copia, si la hubo.
    pub copied_from: Option<String>,
}

/// `group_rename`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct GroupRenameArgs {
    /// `server` o `channel`.
    pub kind: GroupKindArg,
    /// Grupo: id o nombre exacto.
    pub group: String,
    /// Nombre nuevo.
    pub new_name: String,
}

/// Salida de `group_rename`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct GroupRenameOutput {
    /// Id del grupo renombrado.
    pub id: u32,
    /// Nombre anterior.
    pub old_name: String,
    /// Nombre nuevo.
    pub new_name: String,
}

/// `group_add_client` (grupo de SERVIDOR).
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct GroupAddClientArgs {
    /// Grupo de servidor: sgid o nombre exacto.
    pub group: String,
    /// Cliente: cldbid, uid base64 o nickname exacto.
    pub client: String,
}

/// Salida de `group_add_client`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct GroupAddClientOutput {
    /// sgid al que se añadió.
    pub sgid: u32,
    /// Nombre del grupo.
    pub group: String,
    /// cldbid añadido.
    pub cldbid: u32,
    /// Nickname del cliente.
    pub nickname: String,
}

/// `channel_group_assign` (grupo de canal a un cliente en un canal).
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ChannelGroupAssignArgs {
    /// Grupo de canal: cgid o nombre exacto.
    pub channel_group: String,
    /// Canal: cid o ruta.
    pub channel: String,
    /// Cliente: cldbid, uid o nickname exacto.
    pub client: String,
}

/// Salida de `channel_group_assign`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ChannelGroupAssignOutput {
    /// cgid asignado.
    pub cgid: u32,
    /// cid del canal.
    pub cid: u32,
    /// cldbid del cliente.
    pub cldbid: u32,
}

// ---- channel_delete / group_delete / group_remove_client ----

/// `channel_delete`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ChannelDeleteArgs {
    /// Canal: cid o ruta.
    pub channel: String,
    /// `true` = borrar también TODOS los subcanales.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub force: Option<bool>,
    /// `true` = sólo el preview: NADA se ejecuta ni se escribe snapshot
    /// (por defecto `false`: se ejecuta YA, con pre-snapshot automático).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub dry_run: Option<bool>,
}

/// `group_delete`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct GroupDeleteArgs {
    /// `server` o `channel`.
    pub kind: GroupKindArg,
    /// Grupo: id o nombre exacto.
    pub group: String,
    /// `true` = borrar aunque tenga miembros.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub force: Option<bool>,
    /// `true` = sólo el preview: NADA se ejecuta ni se escribe snapshot
    /// (por defecto `false`: se ejecuta YA, con pre-snapshot automático).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub dry_run: Option<bool>,
}

/// `group_remove_client`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct GroupRemoveClientArgs {
    /// Grupo de servidor: sgid o nombre exacto.
    pub group: String,
    /// Cliente: cldbid, uid o nickname exacto.
    pub client: String,
    /// `true` = sólo el preview: NADA se ejecuta ni se escribe snapshot
    /// (por defecto `false`: se ejecuta YA, con pre-snapshot automático).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub dry_run: Option<bool>,
}

// ---- perm_set / perm_remove ----

/// Una entrada de permiso (`perm_set`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct PermEntryArg {
    /// Nombre del permiso (permsid; normaliza U+0332 y trim).
    pub name: String,
    /// Valor crudo: 0/1 para `b_*`, entero i32 para `i_*` (tolerante:
    /// acepta número, cadena numérica o bool).
    #[serde(deserialize_with = "lenient_i64")]
    pub value: i64,
    /// `true` = permiso NEGADO (tolerante: acepta "true"/1).
    #[serde(
        default,
        deserialize_with = "lenient_bool",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub negated: bool,
    /// `true` = flag skip (tolerante: acepta "true"/1).
    #[serde(
        default,
        deserialize_with = "lenient_bool",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub skip: bool,
}

/// `perm_set`.
///
/// El destino va en FORMA PLANA (`target_type` + el campo de ese nivel) o
/// en la LEGADO anidada (`target`; compatibilidad, oculto del esquema).
/// Mezclarlas es error visible — ver [`resolve_target`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PermSetArgs {
    /// EN: target level (flat form). ES: nivel del destino (forma plana).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_type: Option<TargetType>,
    /// EN: sgid or exact group name (required by target_type
    /// `server_group`/`channel_group`). ES: sgid o nombre exacto del grupo
    /// (lo exige target_type `server_group`/`channel_group`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// EN: cid or channel path (required by target_type
    /// `channel`/`channel_client`). ES: cid o ruta del canal (lo exige
    /// target_type `channel`/`channel_client`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// EN: cldbid, base64 uid or exact nickname (required by target_type
    /// `client`/`channel_client`). ES: cldbid, uid base64 o nickname exacto
    /// (lo exige target_type `client`/`channel_client`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// EN: LEGACY nested target `{"server_group": {"group": "VIP"}}`
    /// (compatibility; hidden from the published schema — prefer the flat
    /// form). ES: destino anidado LEGADO `{"server_group": {"group":
    /// "VIP"}}` (compatibilidad; oculto del esquema publicado — prefiere la
    /// forma plana).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Value>,
    /// Entradas a fijar (cualquier cantidad: se aplican TODAS en un solo
    /// comando con `|`; la API agrupa internamente).
    pub perms: Vec<PermEntryArg>,
}

impl PermSetArgs {
    /// El destino pedido (forma plana o legado) o error visible (puro:
    /// falla SIN conexión).
    pub(crate) fn resolved_target(&self) -> Result<PermTargetArg, ToolError> {
        resolve_target(
            self.target_type,
            self.group.as_deref(),
            self.channel.as_deref(),
            self.client.as_deref(),
            self.target.as_ref(),
        )
    }
}

/// Espejo de esquema de [`PermSetArgs`]: idéntico SALVO el campo legado
/// `target`, que NO se publica. schemars 1.x no permite ocultar UN campo
/// del esquema sin `#[serde(skip)]` — que también saltaría la
/// deserialización y rompería el legado — así que el derive vive aquí y
/// [`PermSetArgs`] implementa `JsonSchema` a mano delegando. Mantén los
/// campos y sus doc comments EN SYNC con [`PermSetArgs`].
#[derive(JsonSchema)]
#[allow(dead_code)] // el derive JsonSchema sólo usa los TIPOS: nunca se construye
struct PermSetArgsSchema {
    /// EN: target level (flat form). ES: nivel del destino (forma plana).
    target_type: Option<TargetType>,
    /// EN: sgid or exact group name (required by target_type
    /// `server_group`/`channel_group`). ES: sgid o nombre exacto del grupo
    /// (lo exige target_type `server_group`/`channel_group`).
    group: Option<String>,
    /// EN: cid or channel path (required by target_type
    /// `channel`/`channel_client`). ES: cid o ruta del canal (lo exige
    /// target_type `channel`/`channel_client`).
    channel: Option<String>,
    /// EN: cldbid, base64 uid or exact nickname (required by target_type
    /// `client`/`channel_client`). ES: cldbid, uid base64 o nickname exacto
    /// (lo exige target_type `client`/`channel_client`).
    client: Option<String>,
    /// EN: entries to set (any count; applied in one batched command).
    /// ES: entradas a fijar (cualquier cantidad; se aplican en un único
    /// comando por lotes).
    perms: Vec<PermEntryArg>,
}

impl JsonSchema for PermSetArgs {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("PermSetArgs")
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        PermSetArgsSchema::json_schema(generator)
    }
}

/// Una fila del ESTADO resultante del destino de permisos (tras aplicar):
/// lo que ya tenía el destino (menos lo escrito) más las entradas de esta
/// llamada — la misma forma que expone `perm_list` sin enriquecimiento del
/// catálogo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PermStateRow {
    /// Nombre del permiso (permsid).
    pub name: String,
    /// Valor crudo (bool → 0/1).
    pub value: i64,
    /// ¿Negado?
    pub negated: bool,
    /// ¿Skip (ignora herencia)?
    pub skip: bool,
}

/// Salida de `perm_set` (ejecución directa, sin umbral).
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PermSetOutput {
    /// Destino de los permisos.
    pub target: PermTargetSummary,
    /// Entradas aplicadas.
    pub applied: usize,
    /// EN: resulting permission state of the target AFTER applying — the
    /// pre-write read merged with the written entries (upsert by name; NO
    /// post-read: the write is the source of truth). Verify with THIS, not
    /// with extra perm_list calls.
    /// ES: estado resultante de los permisos del destino TRAS aplicar — la
    /// lectura previa a la escritura fusionada con lo escrito (upsert por
    /// nombre; SIN lectura posterior: la escritura es la fuente de verdad).
    /// Verifica con ESTO, no con llamadas extra a perm_list.
    pub perms: Vec<PermStateRow>,
}

/// `perm_remove`.
///
/// Mismo contrato de destino que [`PermSetArgs`]: forma plana o legado
/// anidado, JAMÁS ambas.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PermRemoveArgs {
    /// EN: target level (flat form). ES: nivel del destino (forma plana).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_type: Option<TargetType>,
    /// EN: sgid or exact group name (required by target_type
    /// `server_group`/`channel_group`). ES: sgid o nombre exacto del grupo
    /// (lo exige target_type `server_group`/`channel_group`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// EN: cid or channel path (required by target_type
    /// `channel`/`channel_client`). ES: cid o ruta del canal (lo exige
    /// target_type `channel`/`channel_client`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// EN: cldbid, base64 uid or exact nickname (required by target_type
    /// `client`/`channel_client`). ES: cldbid, uid base64 o nickname exacto
    /// (lo exige target_type `client`/`channel_client`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// EN: LEGACY nested target `{"server_group": {"group": "VIP"}}`
    /// (compatibility; hidden from the published schema — prefer the flat
    /// form). ES: destino anidado LEGADO `{"server_group": {"group":
    /// "VIP"}}` (compatibilidad; oculto del esquema publicado — prefiere la
    /// forma plana).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Value>,
    /// Nombres de permisos a quitar.
    pub names: Vec<String>,
    /// `true` = sólo el preview: NADA se ejecuta ni se escribe snapshot
    /// (por defecto `false`: se ejecuta YA, con pre-snapshot automático).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub dry_run: Option<bool>,
}

impl PermRemoveArgs {
    /// El destino pedido (forma plana o legado) o error visible (puro:
    /// falla SIN conexión).
    pub(crate) fn resolved_target(&self) -> Result<PermTargetArg, ToolError> {
        resolve_target(
            self.target_type,
            self.group.as_deref(),
            self.channel.as_deref(),
            self.client.as_deref(),
            self.target.as_ref(),
        )
    }
}

/// Espejo de esquema de [`PermRemoveArgs`]: idéntico SALVO el campo legado
/// `target` (mismo motivo que `PermSetArgsSchema`). Mantén los campos y sus
/// doc comments EN SYNC con [`PermRemoveArgs`].
#[derive(JsonSchema)]
#[allow(dead_code)] // el derive JsonSchema sólo usa los TIPOS: nunca se construye
struct PermRemoveArgsSchema {
    /// EN: target level (flat form). ES: nivel del destino (forma plana).
    target_type: Option<TargetType>,
    /// EN: sgid or exact group name (required by target_type
    /// `server_group`/`channel_group`). ES: sgid o nombre exacto del grupo
    /// (lo exige target_type `server_group`/`channel_group`).
    group: Option<String>,
    /// EN: cid or channel path (required by target_type
    /// `channel`/`channel_client`). ES: cid o ruta del canal (lo exige
    /// target_type `channel`/`channel_client`).
    channel: Option<String>,
    /// EN: cldbid, base64 uid or exact nickname (required by target_type
    /// `client`/`channel_client`). ES: cldbid, uid base64 o nickname exacto
    /// (lo exige target_type `client`/`channel_client`).
    client: Option<String>,
    /// EN: names of the permissions to remove. ES: nombres de los permisos
    /// a quitar.
    names: Vec<String>,
    /// EN: `true` = preview only: NOTHING executes and NO snapshot is
    /// written (default `false`: executes NOW with an automatic
    /// pre-snapshot). ES: `true` = sólo el preview: NADA se ejecuta ni se
    /// escribe snapshot (por defecto `false`: se ejecuta YA, con
    /// pre-snapshot automático).
    dry_run: Option<bool>,
}

impl JsonSchema for PermRemoveArgs {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("PermRemoveArgs")
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        PermRemoveArgsSchema::json_schema(generator)
    }
}

// ---- token_* ----

/// `token_create`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct TokenCreateArgs {
    /// Kind del grupo destino: SOLO `server` (los tokens de grupo de canal
    /// exigen un canal destino que la firma no lleva).
    pub kind: GroupKindArg,
    /// Grupo de servidor: sgid o nombre exacto.
    pub group: String,
    /// Descripción de la privilege key.
    #[serde(default)]
    pub description: String,
}

/// Salida de `token_create`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct TokenCreateOutput {
    /// Valor de la privilege key creada.
    pub token: String,
    /// sgid destino.
    pub group_id: u32,
    /// Descripción registrada.
    pub description: String,
}

/// `token_delete`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct TokenDeleteArgs {
    /// Valor EXACTO de la privilege key a borrar.
    pub token: String,
    /// `true` = sólo el preview: NADA se ejecuta (por defecto `false`: se
    /// ejecuta YA). ESTA op NO escribe pre-snapshot: los snapshots no
    /// capturan privilege keys y la op es IRREVERSIBLE.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub dry_run: Option<bool>,
}

/// Una privilege key listada (`token_list`).
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct TokenSummary {
    /// Valor de la key (se MUESTRA: es la tool con la que el dueño reparte
    /// llaves — ver la descripción de `token_list`).
    pub token: String,
    /// Kind del grupo destino (`server`/`channel`).
    pub kind: String,
    /// Id del grupo destino.
    pub group_id: u32,
    /// Canal destino (sólo tokens de grupo de canal).
    pub channel_id: Option<u32>,
    /// Descripción.
    pub description: String,
    /// Creación (unix), si el servidor la trajo.
    pub created: Option<u64>,
}

/// Salida de `token_list`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct TokenListOutput {
    /// Keys existentes.
    pub tokens: Vec<TokenSummary>,
}

// ---- server_edit ----

/// `server_edit` (TODA llamada es destructiva: pre-snapshot automático —
/// `virtualserver_password`/`virtualserver_max_clients` son vectores de
/// bloqueo igual que el security level).
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ServerEditArgs {
    /// Claves `virtualserver_*` validadas contra la lista blanca (ambas
    /// grafías de los grupos por defecto).
    pub settings: BTreeMap<String, String>,
    /// `true` = sólo el preview: NADA se ejecuta ni se escribe snapshot
    /// (por defecto `false`: se ejecuta YA, con pre-snapshot automático).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt_bool"
    )]
    pub dry_run: Option<bool>,
}

/// Salida de una tool destructiva: preview + (si se ejecutó) resultado y
/// pre-snapshot automático.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct DestructiveOutput {
    /// PREVIEW de la operación (sólo lecturas: qué cambia y advertencias).
    pub preview: Value,
    /// `false` = dry-run: NADA se ejecutó y NINGÚN snapshot se escribió.
    pub executed: bool,
    /// Resultado de la ejecución (sólo cuando `executed`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Pre-snapshot automático (`auto-<unix-millis>.json`) escrito ANTES de
    /// ejecutar: la red de seguridad para volver atrás (snapshot_restore).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_snapshot: Option<String>,
    /// Advertencia específica de la tool (irre recuperables, …).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub warning: String,
    /// Nota bilingüe de estado (qué se hizo y cómo volver atrás).
    pub note: String,
}

// ---------------------------------------------------------------------------
// Errores: conversiones a ToolError (visibles, bilingües)
// ---------------------------------------------------------------------------

impl From<ResolveError> for ToolError {
    fn from(error: ResolveError) -> Self {
        ToolError::new(format!(
            "{error} / Spanish: no se pudo resolver la referencia (arriba están los \
             candidatos y sugerencias; usa el id concreto)"
        ))
    }
}

impl From<InvalidInput> for ToolError {
    fn from(error: InvalidInput) -> Self {
        ToolError::new(format!(
            "{error} / Spanish: entrada inválida: corrige el campo mencionado y las \
             sugerencias 'did you mean' si las hay"
        ))
    }
}

/// Parsea una referencia de canal (vacía → error visible).
fn parsed_channel(input: &str) -> Result<ChannelRef, ToolError> {
    ChannelRef::parse(input).map_err(ToolError::from)
}

/// Parsea una referencia de grupo (vacía → error visible).
fn parsed_group(input: &str) -> Result<GroupRef, ToolError> {
    GroupRef::parse(input).map_err(ToolError::from)
}

/// Parsea una referencia de cliente (vacía → error visible).
fn parsed_client(input: &str) -> Result<ClientLookup, ToolError> {
    ClientLookup::parse(input).map_err(ToolError::from)
}

/// Nombre no vacío (chequeo PRE-conexión: los errores de argumentos no
/// deben intentar conectar). (5.5: también la usan las tools de seguridad.)
pub(crate) fn non_empty_name(value: &str, what: &str) -> Result<String, ToolError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ToolError::new(format!(
            "{what} cannot be empty / Spanish: {what} no puede quedar vacío"
        )));
    }
    Ok(trimmed.to_owned())
}

/// Kind válido para `token_create` (PRE-conexión).
pub fn token_create_kind(kind: GroupKindArg) -> Result<GroupKind, ToolError> {
    match kind {
        GroupKindArg::Server => Ok(GroupKind::Server),
        GroupKindArg::Channel => Err(ToolError::new(
            "token_create only supports kind=\"server\": channel-group tokens need a target \
             channel the API does not carry / Spanish: token_create sólo admite \
             kind=\"server\": los tokens de grupo de canal exigen un canal destino que la \
             API no lleva"
                .to_owned(),
        )),
    }
}

// ---------------------------------------------------------------------------
// Rutas de canales (salidas) y resolución de destinos
// ---------------------------------------------------------------------------

/// Ruta completa de un canal existente (sube por los padres; corta ciclos).
fn channel_path(channels: &[Channel], cid: u32) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let mut current = Some(cid);
    let mut steps = 0;
    while let Some(id) = current {
        steps += 1;
        if steps > channels.len() {
            break; // ciclo defensivo: árbol corrupto, no colgar
        }
        let Some(channel) = channels.iter().find(|c| c.cid == id) else {
            break;
        };
        parts.push(&channel.name);
        current = channel.parent.filter(|parent| *parent != 0);
    }
    parts.reverse();
    parts.join("/")
}

/// Resolución de grupos con UNA lectura de lista por kind y por LLAMADA
/// (ola 2 de rendimiento): `servergrouplist`/`channelgrouplist` se leen la
/// PRIMERA vez que se necesitan y se reusan para TODAS las entradas de la
/// misma llamada de `perm_set`/`perm_set_multi` (antes: una lectura por
/// entrada). La lógica de emparejamiento replica EXACTAMENTE
/// `bed_core::resolve::resolve_group` (Id existe / Name exacto
/// normalizado, NotFound con hint y Ambiguous con candidatos ordenados) y
/// reutiliza [`GroupRef`]/[`ResolveError`], así que el error visible no
/// cambia (las etiquetas `what` reflejan las de resolve.rs).
#[derive(Debug, Default)]
pub(crate) struct GroupResolver {
    server: Option<Vec<Group>>,
    channel: Option<Vec<Group>>,
}

impl GroupResolver {
    /// Resuelve una referencia de grupo (id o nombre exacto) contra la
    /// lista en caché (leyéndola una sola vez por kind).
    async fn resolve(
        &mut self,
        api: &impl ServerApi,
        kind: GroupKind,
        r: &GroupRef,
    ) -> Result<u32, ResolveError> {
        let groups: &[Group] = match kind {
            GroupKind::Server => {
                if self.server.is_none() {
                    self.server = Some(api.server_groups().await?);
                }
                self.server.as_deref().unwrap_or_default()
            }
            GroupKind::Channel => {
                if self.channel.is_none() {
                    self.channel = Some(api.channel_groups().await?);
                }
                self.channel.as_deref().unwrap_or_default()
            }
        };
        let (what, id_label) = match kind {
            GroupKind::Server => ("server group", "sgid"),
            GroupKind::Channel => ("channel group", "cgid"),
        };
        match r {
            GroupRef::Id(id) => {
                if groups.iter().any(|g| g.id == *id) {
                    Ok(*id)
                } else {
                    let existing = groups
                        .iter()
                        .map(|g| g.id.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    Err(ResolveError::NotFound {
                        what,
                        reference: id.to_string(),
                        hint: Some(format!(
                            "no {what} with {id_label}={id}; existing ids: {existing}"
                        )),
                    })
                }
            }
            GroupRef::Name(name) => {
                let want = Catalog::normalize(name);
                let mut matches: Vec<&Group> = groups
                    .iter()
                    .filter(|g| Catalog::normalize(&g.name) == want)
                    .collect();
                matches.sort_by_key(|g| g.id);
                match matches.as_slice() {
                    [] => {
                        let existing = groups
                            .iter()
                            .map(|g| format!("'{}'({id_label}={})", g.name, g.id))
                            .collect::<Vec<_>>()
                            .join(", ");
                        Err(ResolveError::NotFound {
                            what,
                            reference: name.clone(),
                            hint: Some(format!(
                                "group names match EXACTLY and are case-sensitive; existing {what}s: {existing}"
                            )),
                        })
                    }
                    [only] => Ok(only.id),
                    _ => Err(ResolveError::Ambiguous {
                        what,
                        reference: name.clone(),
                        candidates: matches
                            .iter()
                            .map(|g| format!("{id_label}={} '{}'", g.id, g.name))
                            .collect(),
                    }),
                }
            }
        }
    }
}

/// Resuelve un [`PermTargetArg`] a (PermTarget, resumen).
async fn resolve_perm_target(
    api: &impl ServerApi,
    target: &PermTargetArg,
) -> Result<(PermTarget, PermTargetSummary), ToolError> {
    let mut groups = GroupResolver::default();
    resolve_perm_target_in(api, &mut groups, target).await
}

/// Igual que [`resolve_perm_target`] pero reutilizando un
/// [`GroupResolver`] (una sola lectura de lista de grupos por llamada,
/// ola 2): es lo que usa el lote `perm_set_multi` para N entradas.
async fn resolve_perm_target_in(
    api: &impl ServerApi,
    groups: &mut GroupResolver,
    target: &PermTargetArg,
) -> Result<(PermTarget, PermTargetSummary), ToolError> {
    let resolved = match target {
        PermTargetArg::ServerGroup { group } => {
            let sgid = groups
                .resolve(api, GroupKind::Server, &parsed_group(group)?)
                .await
                .map_err(ToolError::from)?;
            PermTarget::ServerGroup { sgid }
        }
        PermTargetArg::ChannelGroup { group } => {
            let cgid = groups
                .resolve(api, GroupKind::Channel, &parsed_group(group)?)
                .await
                .map_err(ToolError::from)?;
            PermTarget::ChannelGroup { cgid }
        }
        PermTargetArg::Channel { channel } => {
            let cid = resolve_channel(api, &parsed_channel(channel)?)
                .await
                .map_err(ToolError::from)?;
            PermTarget::Channel { cid }
        }
        PermTargetArg::Client { client } => {
            let found = resolve_client(api, &parsed_client(client)?)
                .await
                .map_err(ToolError::from)?;
            PermTarget::Client {
                cldbid: found.cldbid,
            }
        }
        PermTargetArg::ChannelClient { channel, client } => {
            let cid = resolve_channel(api, &parsed_channel(channel)?)
                .await
                .map_err(ToolError::from)?;
            let found = resolve_client(api, &parsed_client(client)?)
                .await
                .map_err(ToolError::from)?;
            PermTarget::ChannelClient {
                cid,
                cldbid: found.cldbid,
            }
        }
    };
    Ok((resolved.clone(), target_summary(&resolved)))
}

/// Nombre de un grupo por (kind, id) — para previews/salidas.
async fn group_name(api: &impl ServerApi, kind: GroupKind, id: u32) -> Option<String> {
    let groups = match kind {
        GroupKind::Server => api.server_groups().await,
        GroupKind::Channel => api.channel_groups().await,
    };
    groups
        .ok()?
        .into_iter()
        .find(|g| g.id == id)
        .map(|g| g.name)
}

// ---------------------------------------------------------------------------
// CORES SEGUROS (pure: api + args → salida; tests con FakeServer)
// ---------------------------------------------------------------------------

/// Núcleo de `channel_create` (ejecución directa; guards activos en `api`).
pub async fn channel_create_core(
    api: &impl ServerApi,
    view: &CatalogView,
    args: &ChannelCreateArgs,
) -> Result<ChannelCreateOutput, ToolError> {
    let name = non_empty_name(&args.name, "channel name")?;
    let parent = match &args.parent {
        Some(reference) => Some(
            resolve_channel(api, &parsed_channel(reference)?)
                .await
                .map_err(ToolError::from)?,
        ),
        None => None,
    };
    let a = args.clone();
    let props = ChannelProps {
        name: Some(name.clone()),
        topic: a.topic,
        description: a.description,
        password: a.password,
        codec: a.codec,
        codec_quality: a.codec_quality,
        max_clients: a.max_clients,
        flag_permanent: a.permanent,
        ..ChannelProps::default()
    };
    Validator::new(view)
        .channel_props(&props)
        .map_err(ToolError::from)?;
    let channels = api.channels().await.map_err(ToolError::from)?;
    let cid = api
        .create_channel(&name, parent, &props)
        .await
        .map_err(ToolError::from)?;
    let path = match parent {
        Some(parent_cid) => format!("{}/{}", channel_path(&channels, parent_cid), name),
        None => name,
    };
    Ok(ChannelCreateOutput { cid, path })
}

/// Núcleo de `channel_edit` (valida con `Validator::channel_props`: los
/// campos de solo lectura se rechazan con la nota G1).
pub async fn channel_edit_core(
    api: &impl ServerApi,
    view: &CatalogView,
    args: &ChannelEditArgs,
) -> Result<ChannelEditOutput, ToolError> {
    let cid = resolve_channel(api, &parsed_channel(&args.channel)?)
        .await
        .map_err(ToolError::from)?;
    if let Some(new_name) = &args.name {
        non_empty_name(new_name, "channel name")?;
    }
    let a = args.clone();
    let props = ChannelProps {
        name: a.name,
        topic: a.topic,
        description: a.description,
        password: a.password,
        codec: a.codec,
        codec_quality: a.codec_quality,
        max_clients: a.max_clients,
        flag_permanent: a.permanent,
        password_set: a.password_set,
        flag_default: a.flag_default,
        ..ChannelProps::default()
    };
    Validator::new(view)
        .channel_props(&props)
        .map_err(ToolError::from)?;
    api.edit_channel(cid, &props)
        .await
        .map_err(ToolError::from)?;
    let channels = api.channels().await.map_err(ToolError::from)?;
    Ok(ChannelEditOutput {
        cid,
        path: channel_path(&channels, cid),
    })
}

/// Núcleo de `channel_move`.
pub async fn channel_move_core(
    api: &impl ServerApi,
    args: &ChannelMoveArgs,
) -> Result<ChannelMoveOutput, ToolError> {
    let cid = resolve_channel(api, &parsed_channel(&args.channel)?)
        .await
        .map_err(ToolError::from)?;
    if args.new_parent.is_none() && args.to_root.is_none() && args.order.is_none() {
        return Err(ToolError::new(
            "channel_move needs at least one of new_parent / to_root / order / Spanish: \
             channel_move necesita al menos uno de new_parent / to_root / order"
                .to_owned(),
        ));
    }
    if args.to_root == Some(true) && args.new_parent.is_some() {
        return Err(ToolError::new(
            "to_root and new_parent are mutually exclusive / Spanish: to_root y \
             new_parent son excluyentes"
                .to_owned(),
        ));
    }
    let parent = if args.to_root == Some(true) {
        None
    } else {
        match &args.new_parent {
            Some(reference) => Some(
                resolve_channel(api, &parsed_channel(reference)?)
                    .await
                    .map_err(ToolError::from)?,
            ),
            // Conservar el padre actual (sólo reordenar).
            None => {
                let channels = api.channels().await.map_err(ToolError::from)?;
                channels
                    .iter()
                    .find(|c| c.cid == cid)
                    .and_then(|c| c.parent)
                    .filter(|p| *p != 0)
            }
        }
    };
    api.move_channel(cid, parent, args.order)
        .await
        .map_err(ToolError::from)?;
    Ok(ChannelMoveOutput {
        cid,
        parent,
        order: args.order,
    })
}

/// Núcleo de `group_create` (con copia opcional; G2 bloquea copiar un
/// grupo protegido EN LA EJECUCIÓN y el error se superficia).
pub async fn group_create_core(
    api: &impl ServerApi,
    args: &GroupCreateArgs,
) -> Result<GroupCreateOutput, ToolError> {
    let name = non_empty_name(&args.name, "group name")?;
    if let Some(type_) = args.type_
        && type_ > 2
    {
        return Err(ToolError::new(format!(
            "group type_ must be 0 (template), 1 (normal) or 2 (query); got {type_} / \
             Spanish: type_ debe ser 0 (plantilla), 1 (normal) o 2 (query); recibí {type_}"
        )));
    }
    let kind = args.kind.to_core();
    let (id, copied_from) = match &args.copy_from {
        Some(reference) => {
            let src = resolve_group(api, kind, &parsed_group(reference)?)
                .await
                .map_err(ToolError::from)?;
            let id = api
                .copy_group(kind, src, &name, args.type_)
                .await
                .map_err(ToolError::from)?;
            (id, Some(reference.trim().to_owned()))
        }
        None => {
            let id = api
                .create_group(kind, &name, args.type_)
                .await
                .map_err(ToolError::from)?;
            (id, None)
        }
    };
    Ok(GroupCreateOutput {
        id,
        kind: kind_label(kind).to_owned(),
        name,
        copied_from,
    })
}

/// Núcleo de `group_rename` (G2 bloquea renombrar un protegido).
pub async fn group_rename_core(
    api: &impl ServerApi,
    args: &GroupRenameArgs,
) -> Result<GroupRenameOutput, ToolError> {
    let new_name = non_empty_name(&args.new_name, "new group name")?;
    let kind = args.kind.to_core();
    let id = resolve_group(api, kind, &parsed_group(&args.group)?)
        .await
        .map_err(ToolError::from)?;
    let old_name = group_name(api, kind, id)
        .await
        .unwrap_or_else(|| id.to_string());
    api.rename_group(kind, id, &new_name)
        .await
        .map_err(ToolError::from)?;
    Ok(GroupRenameOutput {
        id,
        old_name,
        new_name,
    })
}

/// Núcleo de `group_add_client` (grupo de servidor).
pub async fn group_add_client_core(
    api: &impl ServerApi,
    args: &GroupAddClientArgs,
) -> Result<GroupAddClientOutput, ToolError> {
    let sgid = resolve_group(api, GroupKind::Server, &parsed_group(&args.group)?)
        .await
        .map_err(ToolError::from)?;
    let client = resolve_client(api, &parsed_client(&args.client)?)
        .await
        .map_err(ToolError::from)?;
    let group = group_name(api, GroupKind::Server, sgid)
        .await
        .unwrap_or_else(|| sgid.to_string());
    api.set_server_group_member(sgid, client.cldbid, true)
        .await
        .map_err(ToolError::from)?;
    Ok(GroupAddClientOutput {
        sgid,
        group,
        cldbid: client.cldbid,
        nickname: client.nickname,
    })
}

/// Núcleo de `channel_group_assign`.
pub async fn channel_group_assign_core(
    api: &impl ServerApi,
    args: &ChannelGroupAssignArgs,
) -> Result<ChannelGroupAssignOutput, ToolError> {
    let cgid = resolve_group(api, GroupKind::Channel, &parsed_group(&args.channel_group)?)
        .await
        .map_err(ToolError::from)?;
    let cid = resolve_channel(api, &parsed_channel(&args.channel)?)
        .await
        .map_err(ToolError::from)?;
    let client = resolve_client(api, &parsed_client(&args.client)?)
        .await
        .map_err(ToolError::from)?;
    api.set_channel_group_of_client(cgid, cid, client.cldbid)
        .await
        .map_err(ToolError::from)?;
    Ok(ChannelGroupAssignOutput {
        cgid,
        cid,
        cldbid: client.cldbid,
    })
}

/// Estado actual del destino, tolerante al 1281 "sin permisos asignados"
/// (señal REAL de lista vacía — caps C; mismo tratamiento que G3(c) en
/// guards.rs). Lectura previa de `perm_set` (ola 2: alimenta el estado
/// resultante de la salida).
async fn read_permissions_lenient(
    api: &impl ServerApi,
    target: &PermTarget,
) -> Result<Vec<PermEntry>, ToolError> {
    match api.permissions(target).await {
        Ok(perms) => Ok(perms),
        Err(ApiError::Server(TsError::Empty { .. })) => Ok(Vec::new()),
        Err(error) => Err(ToolError::from(error)),
    }
}

/// Estado RESULTANTE del destino (puro): la lectura previa MENOS los
/// nombres escritos, MÁS las entradas validadas (upsert por nombre
/// normalizado; ordenado por nombre como `perm_list`). La escritura es la
/// fuente de verdad de lo aplicado — un único comando con `|` cuyo upsert
/// sustituye exactamente esas entradas — así que NO hace falta lectura
/// posterior para construir la salida (decisión documentada, ola 2).
fn merge_perm_state(pre: &[PermEntry], written: &[PermEntry]) -> Vec<PermStateRow> {
    let written_names: std::collections::HashSet<String> = written
        .iter()
        .map(|e| Catalog::normalize(&e.name))
        .collect();
    let mut rows: Vec<PermStateRow> = pre
        .iter()
        .filter(|e| !written_names.contains(&Catalog::normalize(&e.name)))
        .map(|e| PermStateRow {
            name: e.name.clone(),
            value: e.value.raw(),
            negated: e.negated,
            skip: e.skip,
        })
        .collect();
    for e in written {
        rows.push(PermStateRow {
            name: e.name.clone(),
            value: e.value.raw(),
            negated: e.negated,
            skip: e.skip,
        });
    }
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    rows
}

/// Núcleo de `perm_set` (crea SU resolución por llamada): ver
/// [`perm_set_core_in`].
pub async fn perm_set_core(
    api: &impl ServerApi,
    view: &CatalogView,
    args: &PermSetArgs,
) -> Result<PermSetOutput, ToolError> {
    let mut groups = GroupResolver::default();
    perm_set_core_in(api, view, &mut groups, args).await
}

/// Núcleo de `perm_set` con resolución COMPARTIDA (ola 2): `groups` es el
/// caché de listas de grupos de la llamada — `perm_set_multi` lo crea UNA
/// vez y lo reusa para todas sus entradas (1 lectura de
/// servergrouplist/channelgrouplist por llamada en vez de una por entrada).
///
/// Coste en comandos por entrada: 1 lectura previa del estado del destino
/// (alimenta `perms` de la salida; el modelo ya no necesita un perm_list de
/// verificación) + 1 escritura en lote. La decisión de estado: lectura
/// PREVIA + upsert lógico ([`merge_perm_state`]), SIN lectura posterior.
///
/// Orden por entrada: validar contra el catálogo (puro, sin comandos) →
/// resolver el destino → leer el estado actual → escribir.
pub(crate) async fn perm_set_core_in(
    api: &impl ServerApi,
    view: &CatalogView,
    groups: &mut GroupResolver,
    args: &PermSetArgs,
) -> Result<PermSetOutput, ToolError> {
    if args.perms.is_empty() {
        return Err(ToolError::new(
            "perms cannot be empty / Spanish: la lista de permisos no puede quedar vacía"
                .to_owned(),
        ));
    }
    let target_arg = args.resolved_target()?;
    let entries: Vec<PermEntry> = args
        .perms
        .iter()
        .map(|e| PermEntry {
            name: e.name.clone(),
            id: None,
            value: PermValue::Int(e.value),
            negated: e.negated,
            skip: e.skip,
        })
        .collect();
    let validated = Validator::new(view)
        .perm_entries(&entries)
        .map_err(ToolError::from)?;
    let (target, summary) = resolve_perm_target_in(api, groups, &target_arg).await?;

    // Lectura PREVIA del estado (1 cmd): valida el estado actual y alimenta
    // el estado resultante de la salida (1281 → lista vacía, señal real).
    let pre = read_permissions_lenient(api, &target).await?;

    let applied = validated.len();
    api.set_permissions(&target, &validated)
        .await
        .map_err(ToolError::from)?;
    Ok(PermSetOutput {
        target: summary,
        applied,
        perms: merge_perm_state(&pre, &validated),
    })
}

/// Núcleo de `token_create` (G2 bloquea tokens hacia grupos protegidos).
pub async fn token_create_core(
    api: &impl ServerApi,
    args: &TokenCreateArgs,
) -> Result<TokenCreateOutput, ToolError> {
    let kind = token_create_kind(args.kind)?;
    let group_id = resolve_group(api, kind, &parsed_group(&args.group)?)
        .await
        .map_err(ToolError::from)?;
    let token = api
        .token_create(kind, group_id, &args.description)
        .await
        .map_err(ToolError::from)?;
    Ok(TokenCreateOutput {
        token,
        group_id,
        description: args.description.clone(),
    })
}

/// Núcleo de `token_list` (el VALOR de la key se muestra: es la tool del
/// dueño para repartir llaves).
pub async fn token_list_core(api: &impl ServerApi) -> Result<TokenListOutput, ToolError> {
    let tokens = match api.tokens().await {
        Ok(tokens) => tokens,
        // Sin keys el servidor responde 1281 vacío (REAL): lista vacía.
        Err(ApiError::Server(TsError::Empty { .. })) => Vec::new(),
        Err(error) => return Err(ToolError::from(error)),
    };
    Ok(TokenListOutput {
        tokens: tokens
            .into_iter()
            .map(|t: TokenEntry| TokenSummary {
                token: t.token,
                kind: kind_label(t.kind).to_owned(),
                group_id: t.group_id,
                channel_id: t.channel_id,
                description: t.description,
                created: t.created,
            })
            .collect(),
    })
}

// ---------------------------------------------------------------------------
// CORES DESTRUCTIVOS: resuelven + juntan el preview + PendingOp (sin ejecutar)
// ---------------------------------------------------------------------------

/// Núcleo de `channel_delete` (preview: hijos + ocupantes; SIN efectos).
pub async fn channel_delete_plan(
    api: &impl ServerApi,
    channel: &ChannelRef,
    force: bool,
) -> Result<(PendingOp, Value), ToolError> {
    let cid = resolve_channel(api, channel)
        .await
        .map_err(ToolError::from)?;
    let channels = api.channels().await.map_err(ToolError::from)?;
    let Some(target) = channels.iter().find(|c| c.cid == cid) else {
        return Err(ToolError::new(format!(
            "channel cid={cid} vanished between resolution and preview / Spanish: el canal \
             cid={cid} desapareció entre la resolución y el preview"
        )));
    };
    let children = channels
        .iter()
        .filter(|c| c.parent == Some(cid))
        .map(|c| format!("'{}'(cid={})", c.name, c.cid))
        .collect::<Vec<_>>();
    // Ocupantes: lectura BEST-EFFORT SOLO ante `Unsupported` (servidores que
    // no componen clientlist); un error real de lectura PROPAGA (fail-closed
    // del preview: sin datos fiables no se emite el plan).
    let occupants = match api.clients().await {
        Ok(clients) => Some(
            clients
                .iter()
                .filter(|c| c.channel == Some(cid))
                .map(|c| c.nickname.clone())
                .collect::<Vec<_>>(),
        ),
        Err(ApiError::Unsupported(_)) => None,
        Err(error) => return Err(ToolError::from(error)),
    };
    let op = PendingOp::ChannelDelete {
        cid,
        name: target.name.clone(),
        force,
    };
    let preview = json!({
        "op": "channel_delete",
        "cid": cid,
        "name": target.name,
        "children": children,
        "force": force,
        "occupants": occupants,
        "warning": if force {
            "force=true deletes ALL subchannels recursively / force=true borra TODOS los \
             subcanales de forma recursiva"
        } else {
            "force=false fails if the channel has subchannels or occupants / force=false \
             falla si el canal tiene subcanales u ocupantes"
        },
    });
    Ok((op, preview))
}

/// Núcleo de `group_delete` (preview: miembros conectados + nº de permisos).
pub async fn group_delete_plan(
    api: &impl ServerApi,
    kind: GroupKind,
    group: &GroupRef,
    force: bool,
) -> Result<(PendingOp, Value), ToolError> {
    let id = resolve_group(api, kind, group)
        .await
        .map_err(ToolError::from)?;
    let name = group_name(api, kind, id).await.ok_or_else(|| {
        ToolError::new(format!(
            "group id={id} vanished between resolution and preview / Spanish: el grupo \
             id={id} desapareció entre la resolución y el preview"
        ))
    })?;
    // Miembros conectados (best-effort SOLO ante `Unsupported`; los grupos de
    // canal no exponen membresía por clients()) y nº de permisos asignados.
    // Un error real de lectura PROPAGA (fail-closed del preview).
    let connected = match kind {
        GroupKind::Channel => None,
        GroupKind::Server => match api.clients().await {
            Ok(clients) => Some(
                clients
                    .iter()
                    .filter(|c| c.server_groups.contains(&id))
                    .map(|c| c.nickname.clone())
                    .collect::<Vec<_>>(),
            ),
            Err(ApiError::Unsupported(_)) => None,
            Err(error) => return Err(ToolError::from(error)),
        },
    };
    let assigned_perms = match kind {
        GroupKind::Server => api.permissions(&PermTarget::ServerGroup { sgid: id }).await,
        GroupKind::Channel => {
            api.permissions(&PermTarget::ChannelGroup { cgid: id })
                .await
        }
    };
    let assigned_perms = match assigned_perms {
        Ok(perms) => Some(perms.len()),
        Err(ApiError::Unsupported(_)) => None,
        Err(error) => return Err(ToolError::from(error)),
    };
    let op = PendingOp::GroupDelete {
        kind,
        id,
        name: name.clone(),
        force,
    };
    let preview = json!({
        "op": "group_delete",
        "kind": kind_label(kind),
        "id": id,
        "name": name,
        "connected_members": connected,
        "assigned_perms": assigned_perms,
        "force": force,
        "warning": "deleting a group drops its members and its permission list / borrar \
             un grupo expulsa a sus miembros y destruye su lista de permisos",
    });
    Ok((op, preview))
}

/// Núcleo de `group_remove_client`.
pub async fn group_remove_client_plan(
    api: &impl ServerApi,
    group: &GroupRef,
    client: &ClientLookup,
) -> Result<(PendingOp, Value), ToolError> {
    let sgid = resolve_group(api, GroupKind::Server, group)
        .await
        .map_err(ToolError::from)?;
    let found = resolve_client(api, client).await.map_err(ToolError::from)?;
    let group_name = group_name(api, GroupKind::Server, sgid)
        .await
        .unwrap_or_else(|| sgid.to_string());
    let op = PendingOp::GroupRemoveClient {
        sgid,
        group_name: group_name.clone(),
        cldbid: found.cldbid,
        nickname: found.nickname.clone(),
    };
    let preview = json!({
        "op": "group_remove_client",
        "sgid": sgid,
        "group": group_name,
        "cldbid": found.cldbid,
        "client": found.nickname,
        "warning": "the client loses this group's permissions immediately / el cliente \
             pierde los permisos de este grupo de inmediato",
    });
    Ok((op, preview))
}

/// Núcleo de `perm_remove` (preview: valores ACTUALES de los permisos).
pub async fn perm_remove_plan(
    api: &impl ServerApi,
    view: &CatalogView,
    args: &PermRemoveArgs,
) -> Result<(PendingOp, Value), ToolError> {
    if args.names.is_empty() {
        return Err(ToolError::new(
            "names cannot be empty / Spanish: la lista de nombres no puede quedar vacía".to_owned(),
        ));
    }
    let target_arg = args.resolved_target()?;
    let (target, summary) = resolve_perm_target(api, &target_arg).await?;
    let mut names: Vec<String> = Vec::with_capacity(args.names.len());
    for raw in &args.names {
        let normalized = Validator::new(view)
            .perm_name(raw)
            .map_err(ToolError::from)?;
        if names.contains(&normalized) {
            return Err(ToolError::new(format!(
                "duplicate permission '{normalized}' in the removal list / Spanish: \
                 permiso duplicado '{normalized}' en la lista a quitar"
            )));
        }
        names.push(normalized);
    }
    let current = api.permissions(&target).await.map_err(ToolError::from)?;
    let current_values: Vec<Value> = names
        .iter()
        .filter_map(|name| {
            current
                .iter()
                .find(|e| Catalog::normalize(&e.name) == *name)
                .map(|e| {
                    json!({
                        "name": e.name, "value": e.value.raw(),
                        "negated": e.negated, "skip": e.skip,
                    })
                })
        })
        .collect();
    let op = PendingOp::PermRemove {
        target: target.clone(),
        names: names.clone(),
    };
    let preview = json!({
        "op": "perm_remove",
        "target": summary,
        "names": names,
        "current_values": current_values,
        "note": "only the permissions listed in current_values exist today / sólo los \
             permisos de current_values existen hoy (el resto ya está ausente)",
    });
    Ok((op, preview))
}

/// Núcleo de `token_delete` (preview: grupo destino de la key). La op es
/// IRREVERSIBLE (hallazgo de fidelidad §1.5): el `warning` del preview — y
/// la nota de la ejecución ([`EXECUTED_NOTE_TOKEN_DELETE`]) — lo explican.
pub async fn token_delete_plan(
    api: &impl ServerApi,
    token: &str,
) -> Result<(PendingOp, Value), ToolError> {
    let token = non_empty_name(token, "token")?;
    let tokens = match api.tokens().await {
        Ok(tokens) => tokens,
        Err(ApiError::Server(TsError::Empty { .. })) => Vec::new(),
        Err(error) => return Err(ToolError::from(error)),
    };
    let Some(entry) = tokens.iter().find(|t| t.token == token) else {
        return Err(ToolError::new(format!(
            "token not found (tokenlist has {} key(s)) / Spanish: token no encontrada \
             (tokenlist tiene {} key(s)); pídela de nuevo con token_list",
            tokens.len(),
            tokens.len()
        )));
    };
    let op = PendingOp::TokenDelete {
        token: entry.token.clone(),
        kind: entry.kind,
        group_id: entry.group_id,
        description: entry.description.clone(),
    };
    let preview = json!({
        "op": "token_delete",
        "token": entry.token,
        "kind": kind_label(entry.kind),
        "group_id": entry.group_id,
        "channel_id": entry.channel_id,
        "description": entry.description,
        "warning": format!(
            "{TOKEN_DELETE_WARNING} Whoever holds this key loses the path to the \
             group / quien tenga esta key pierde el camino al grupo"
        ),
    });
    Ok((op, preview))
}

/// Núcleo de `server_edit` (preview: valor VIEJO por clave; la ejecución es
/// destructiva con pre-snapshot — hallazgo 9).
pub async fn server_edit_plan(
    api: &impl ServerApi,
    view: &CatalogView,
    args: &ServerEditArgs,
) -> Result<(PendingOp, Value), ToolError> {
    if args.settings.is_empty() {
        return Err(ToolError::new(
            "settings cannot be empty / Spanish: settings no puede quedar vacío".to_owned(),
        ));
    }
    Validator::new(view)
        .server_edit_props(&args.settings)
        .map_err(ToolError::from)?;
    let info = api.server_info().await.map_err(ToolError::from)?;
    let changes: Vec<Value> = args
        .settings
        .iter()
        .map(|(key, new)| {
            json!({
                "key": key,
                "old": info.properties.get(key).cloned()
                    .unwrap_or_else(|| "<unset>".to_owned()),
                "new": new,
            })
        })
        .collect();
    let op = PendingOp::ServerEdit {
        props: args.settings.clone(),
    };
    let preview = json!({
        "op": "server_edit",
        "changes": changes,
        "warning": "server-wide settings affect EVERY client (password/maxclients can \
             lock the server) / los ajustes del servidor afectan a TODOS los clientes \
             (password/maxclients pueden bloquear el servidor)",
    });
    Ok((op, preview))
}

// ---------------------------------------------------------------------------
// Auditoría + wrappers de las tools
// ---------------------------------------------------------------------------

/// Escribe un evento de auditoría del perfil (fail-closed en emisión).
/// (5.5: también la usan las tools de `tools/security.rs`.)
pub(crate) fn audit_event(
    state: &ConnectedProfile,
    session_id: &str,
    tool: &str,
    arguments: Value,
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
        plan_id: None, // sin tokens no hay plan que referenciar (3.5 retirado)
    };
    state.audit().log(&event).map_err(ToolError::from)
}

/// Tope de nombres de permisos por evento de auditoría de `perm_set`
/// (MINOR-8): los nombres no son secretos, pero el evento no debe crecer
/// sin límite.
const AUDIT_PERM_NAMES_LIMIT: usize = 100;

/// Argumentos de auditoría de `perm_set` (MINOR-8): destino + conteo + los
/// nombres NORMALIZADOS ([`Catalog::normalize`]) de las entradas aplicadas,
/// ACOTADOS a los primeros [`AUDIT_PERM_NAMES_LIMIT`] con un marcador
/// `"… (+N more)"` si hay más.
pub fn perm_set_audit_arguments(target: &PermTargetArg, perms: &[PermEntryArg]) -> Value {
    let total = perms.len();
    let mut names: Vec<String> = perms
        .iter()
        .take(AUDIT_PERM_NAMES_LIMIT)
        .map(|entry| Catalog::normalize(&entry.name))
        .collect();
    if total > AUDIT_PERM_NAMES_LIMIT {
        names.push(format!("… (+{} more)", total - AUDIT_PERM_NAMES_LIMIT));
    }
    json!({ "target": target, "count": total, "names": names })
}

/// Argumentos de auditoría de `token_create` (MINOR-7): el grupo RESUELTO
/// (nombre, o id si el nombre no está disponible), el kind —siempre
/// `server`— y la descripción pedida. El VALOR del token JAMÁS entra en el
/// evento (es el secreto que se reparte; `AuditLog` además lo redactaría
/// por clave al escribir).
pub fn token_create_audit_arguments(group: &str, description: &str) -> Value {
    json!({ "group": group, "kind": "server", "description": description })
}

/// Una destructiva lista para ejecutar: la op resuelta, su preview y la
/// advertencia específica de la tool ("" para las ops simples, cuyo preview
/// ya lleva la advertencia dentro).
#[derive(Debug, Clone)]
pub struct DestructiveRequest {
    /// La operación resuelta (ids, permisos, props concretos).
    pub op: PendingOp,
    /// Preview específico de la operación (sólo lecturas).
    pub preview: Value,
    /// Advertencia específica de la tool (irre recuperables, …).
    pub warning: String,
}

/// Motor común de las tools destructivas (offline-testeable con FakeServer):
/// dry-run (preview tal cual) o ejecución inmediata vía [`execute_op`]
/// (pre-snapshot automático primero). La auditoría NO vive aquí (la añade
/// [`execute_with_audit`], que conoce el [`ToolCtx`] real).
pub async fn run_destructive<T: SnapshotSource + Clone>(
    api: &GuardedApi<T>,
    request: DestructiveRequest,
    dry_run: bool,
    snapshots_dir: &Path,
) -> Result<DestructiveOutput, ApiError> {
    // Dry-run PRIMERO: preview tal cual, SIN efectos y SIN snapshot.
    if dry_run {
        return Ok(DestructiveOutput {
            preview: request.preview,
            executed: false,
            result: None,
            auto_snapshot: None,
            warning: request.warning,
            note: DRY_RUN_NOTE.to_owned(),
        });
    }
    let execution = execute_op(api, &request.op, snapshots_dir).await?;
    Ok(DestructiveOutput {
        preview: request.preview,
        executed: true,
        result: Some(execution.result),
        auto_snapshot: execution.auto_snapshot,
        warning: request.warning,
        note: executed_note_for(&request.op).to_owned(),
    })
}

/// Ejecuta una destructiva con auditoría: dry-run (preview, sin efectos ni
/// snapshot) o ejecución inmediata con pre-snapshot automático + auditoría
/// ok/fail (fail-closed: si la auditoría no se puede escribir tras una
/// ejecución CORRECTA, el error lo dice explícitamente — la op ya está
/// hecha).
pub(crate) async fn execute_with_audit(
    ctx: &ToolCtx,
    state: &Arc<ConnectedProfile>,
    tool: &str,
    arguments: Value,
    request: DestructiveRequest,
    dry_run: bool,
) -> Result<DestructiveOutput, ToolError> {
    // Dry-run: sin efectos (no audita: cero mutaciones, como las tools de
    // sólo lectura).
    if dry_run {
        let snapshots_dir = data::snapshots_dir(ctx.profiles.data_dir(), state.name());
        return run_destructive(state.api(), request, true, &snapshots_dir)
            .await
            .map_err(ToolError::from);
    }
    // Pre-snapshot automático en el directorio del perfil (5.5: los
    // auto-*.json del executor y de las ops simples conviven aquí).
    let snapshots_dir = data::snapshots_dir(ctx.profiles.data_dir(), state.name());
    match execute_op(state.api(), &request.op, &snapshots_dir).await {
        Ok(execution) => {
            if let Err(error) =
                audit_event(state, ctx.session_id(), tool, arguments, AuditOutcome::Ok)
            {
                // La op YA se ejecutó: el error lo dice explícitamente.
                return Err(ToolError::new(format!(
                    "{error} / Spanish: la operación SÍ se ejecutó, pero la auditoría no se \
                     pudo escribir; revisa el directorio de datos del perfil"
                )));
            }
            Ok(DestructiveOutput {
                preview: request.preview,
                executed: true,
                result: Some(execution.result),
                auto_snapshot: execution.auto_snapshot,
                warning: request.warning,
                note: executed_note_for(&request.op).to_owned(),
            })
        }
        Err(error) => {
            // Best-effort: el modelo debe ver la causa REAL del fallo.
            let _ = audit_event(
                state,
                ctx.session_id(),
                tool,
                arguments,
                AuditOutcome::Err {
                    code: "tool_error".to_owned(),
                    message: error.to_string(),
                },
            );
            Err(ToolError::from(error))
        }
    }
}

/// Herramientas de cambios (tarea 5.3): seguras (ejecución directa) y
/// destructivas (ejecución inmediata con pre-snapshot automático).
///
/// English: change tools — channels, groups, permissions (5 levels),
/// privilege keys, server settings; destructive ops execute IMMEDIATELY
/// (an automatic pre-snapshot auto-*.json is written first; dry_run=true
/// previews with zero effects).
/// Español: herramientas de cambios — canales, grupos, permisos (5
/// niveles), privilege keys, ajustes del servidor; las destructivas se
/// ejecutan YA (antes se escribe un pre-snapshot automático auto-*.json;
/// dry_run=true sólo muestra el preview, sin efectos).
#[tool_router(router = changes_tools, vis = "pub(crate)", allow_empty)]
impl BotServer {
    /// English: create a channel (safe: executes now) and return its cid + path.
    /// Español: crea un canal (segura: se ejecuta ya) y devuelve su cid + ruta.
    /// Ejemplo / Example: {"name":"Sala VIP","permanent":true,"topic":"Zona VIP"}
    #[tool(name = "channel_create")]
    async fn channel_create(
        &self,
        Parameters(args): Parameters<ChannelCreateArgs>,
    ) -> Result<Json<ChannelCreateOutput>, ToolError> {
        non_empty_name(&args.name, "channel name")?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(
            channel_create_core(state.api(), state.catalog(), &args).await?,
        ))
    }

    /// English: edit channel props (read-only fields are rejected with the G1 note).
    /// Español: edita propiedades de un canal (los campos de solo lectura se rechazan con la nota G1).
    /// Ejemplo / Example: {"channel":"Sala VIP","topic":"Nuevo topic"}
    #[tool(name = "channel_edit")]
    async fn channel_edit(
        &self,
        Parameters(args): Parameters<ChannelEditArgs>,
    ) -> Result<Json<ChannelEditOutput>, ToolError> {
        parsed_channel(&args.channel)?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(
            channel_edit_core(state.api(), state.catalog(), &args).await?,
        ))
    }

    /// English: move a channel (new parent, root, or order among siblings).
    /// Español: mueve un canal (nuevo padre, raíz u orden entre hermanos).
    /// Ejemplo / Example: {"channel":"Sala VIP","order":4}
    #[tool(name = "channel_move")]
    async fn channel_move(
        &self,
        Parameters(args): Parameters<ChannelMoveArgs>,
    ) -> Result<Json<ChannelMoveOutput>, ToolError> {
        parsed_channel(&args.channel)?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(channel_move_core(state.api(), &args).await?))
    }

    /// English: DESTRUCTIVE delete a channel — EXECUTES IMMEDIATELY (an automatic pre-snapshot auto-*.json is written first; G1/G5 still guard); dry_run=true returns the preview with zero effects.
    /// Español: DESTRUCTIVA borra un canal — se ejecuta YA (antes se escribe un pre-snapshot automático auto-*.json; G1/G5 siguen vigentes); dry_run=true devuelve el preview sin efectos.
    #[tool(name = "channel_delete")]
    async fn channel_delete(
        &self,
        Parameters(args): Parameters<ChannelDeleteArgs>,
    ) -> Result<Json<DestructiveOutput>, ToolError> {
        let channel = parsed_channel(&args.channel)?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let force = args.force.unwrap_or(false);
        let (op, preview) = channel_delete_plan(state.api(), &channel, force).await?;
        let arguments = json!({ "channel": args.channel, "force": force, "dry_run": args.dry_run });
        let output = execute_with_audit(
            &ctx,
            &state,
            "channel_delete",
            arguments,
            DestructiveRequest {
                op,
                preview,
                warning: String::new(),
            },
            args.dry_run.unwrap_or(false),
        )
        .await?;
        Ok(Json(output))
    }

    /// English: create a server/channel group, optionally copying permissions from another group (G2 protects Server Admin).
    /// Español: crea un grupo de servidor/canal, opcionalmente copiando permisos de otro (G2 protege a Server Admin).
    /// Ejemplo / Example: {"kind":"server","name":"VIP","type_":1}
    #[tool(name = "group_create")]
    async fn group_create(
        &self,
        Parameters(args): Parameters<GroupCreateArgs>,
    ) -> Result<Json<GroupCreateOutput>, ToolError> {
        non_empty_name(&args.name, "group name")?;
        if let Some(reference) = &args.copy_from {
            parsed_group(reference)?;
        }
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(group_create_core(state.api(), &args).await?))
    }

    /// English: rename a group (G2 blocks protected Server Admin groups).
    /// Español: renombra un grupo (G2 bloquea los Server Admin protegidos).
    #[tool(name = "group_rename")]
    async fn group_rename(
        &self,
        Parameters(args): Parameters<GroupRenameArgs>,
    ) -> Result<Json<GroupRenameOutput>, ToolError> {
        parsed_group(&args.group)?;
        non_empty_name(&args.new_name, "new group name")?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(group_rename_core(state.api(), &args).await?))
    }

    /// English: add a client to a SERVER group (safe; G2/G3 guard the protected ones).
    /// Español: añade un cliente a un grupo de SERVIDOR (segura; G2/G3 guardan los protegidos).
    #[tool(name = "group_add_client")]
    async fn group_add_client(
        &self,
        Parameters(args): Parameters<GroupAddClientArgs>,
    ) -> Result<Json<GroupAddClientOutput>, ToolError> {
        parsed_group(&args.group)?;
        parsed_client(&args.client)?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(group_add_client_core(state.api(), &args).await?))
    }

    /// English: DESTRUCTIVE delete a server/channel group — EXECUTES IMMEDIATELY with an automatic pre-snapshot first (G1/G2/G3 still guard; dry_run=true previews).
    /// Español: DESTRUCTIVA borra un grupo de servidor/canal — se ejecuta YA con pre-snapshot automático antes (G1/G2/G3 siguen vigentes; dry_run=true sólo muestra el preview).
    #[tool(name = "group_delete")]
    async fn group_delete(
        &self,
        Parameters(args): Parameters<GroupDeleteArgs>,
    ) -> Result<Json<DestructiveOutput>, ToolError> {
        let group = parsed_group(&args.group)?;
        let kind = args.kind.to_core();
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let force = args.force.unwrap_or(false);
        let (op, preview) = group_delete_plan(state.api(), kind, &group, force).await?;
        let arguments = json!({ "kind": args.kind, "group": args.group, "force": force, "dry_run": args.dry_run });
        let output = execute_with_audit(
            &ctx,
            &state,
            "group_delete",
            arguments,
            DestructiveRequest {
                op,
                preview,
                warning: String::new(),
            },
            args.dry_run.unwrap_or(false),
        )
        .await?;
        Ok(Json(output))
    }

    /// English: DESTRUCTIVE remove a client from a SERVER group — EXECUTES IMMEDIATELY with an automatic pre-snapshot first (dry_run=true previews).
    /// Español: DESTRUCTIVA quita un cliente de un grupo de SERVIDOR — se ejecuta YA con pre-snapshot automático antes (dry_run=true sólo muestra el preview).
    #[tool(name = "group_remove_client")]
    async fn group_remove_client(
        &self,
        Parameters(args): Parameters<GroupRemoveClientArgs>,
    ) -> Result<Json<DestructiveOutput>, ToolError> {
        let group = parsed_group(&args.group)?;
        let client = parsed_client(&args.client)?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let (op, preview) = group_remove_client_plan(state.api(), &group, &client).await?;
        let arguments =
            json!({ "group": args.group, "client": args.client, "dry_run": args.dry_run });
        let output = execute_with_audit(
            &ctx,
            &state,
            "group_remove_client",
            arguments,
            DestructiveRequest {
                op,
                preview,
                warning: String::new(),
            },
            args.dry_run.unwrap_or(false),
        )
        .await?;
        Ok(Json(output))
    }

    /// English: assign a CHANNEL group to a client inside a channel (safe).
    /// Español: asigna un grupo de CANAL a un cliente dentro de un canal (segura).
    #[tool(name = "channel_group_assign")]
    async fn channel_group_assign(
        &self,
        Parameters(args): Parameters<ChannelGroupAssignArgs>,
    ) -> Result<Json<ChannelGroupAssignOutput>, ToolError> {
        parsed_group(&args.channel_group)?;
        parsed_channel(&args.channel)?;
        parsed_client(&args.client)?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(channel_group_assign_core(state.api(), &args).await?))
    }

    /// English: set permissions by name on any of the 5 targets — ANY entry count applies directly (catalog validation + guards + audit; one batched command). The response carries `perms`: the target's resulting permission state after applying — verify with it, no extra perm_list calls.
    /// Español: fija permisos por nombre en cualquiera de los 5 destinos — cualquier cantidad se aplica directamente (validación de catálogo + guards + auditoría; un único comando por lotes). La respuesta trae `perms`: el estado resultante de los permisos del destino tras aplicar — verifica con él, sin llamadas extra a perm_list.
    /// Ejemplo / Example: {"target_type":"server_group","group":"VIP","perms":[{"name":"b_channel_create_permanent","value":1}]}
    #[tool(name = "perm_set")]
    async fn perm_set(
        &self,
        Parameters(args): Parameters<PermSetArgs>,
    ) -> Result<Json<PermSetOutput>, ToolError> {
        if args.perms.is_empty() {
            return Err(ToolError::new(
                "perms cannot be empty / Spanish: la lista de permisos no puede quedar vacía"
                    .to_owned(),
            ));
        }
        // El destino se valida PRE-conexión (error visible sin tocar la red).
        let target_arg = args.resolved_target()?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let arguments = perm_set_audit_arguments(&target_arg, &args.perms);
        match perm_set_core(state.api(), state.catalog(), &args).await {
            Ok(output) => {
                // Auditoría fail-closed (la op YA está aplicada si falla
                // la escritura: el error lo dice explícitamente).
                if let Err(error) = audit_event(
                    &state,
                    ctx.session_id(),
                    "perm_set",
                    arguments,
                    AuditOutcome::Ok,
                ) {
                    return Err(ToolError::new(format!(
                        "{error} / Spanish: los permisos SÍ se aplicaron, pero la auditoría \
                         no se pudo escribir; revisa el directorio de datos del perfil"
                    )));
                }
                Ok(Json(output))
            }
            Err(error) => {
                // Best-effort: el modelo debe ver la causa REAL del fallo.
                let _ = audit_event(
                    &state,
                    ctx.session_id(),
                    "perm_set",
                    arguments,
                    AuditOutcome::Err {
                        code: "tool_error".to_owned(),
                        message: error.message().to_owned(),
                    },
                );
                Err(error)
            }
        }
    }

    /// English: DESTRUCTIVE remove permissions by name from any of the 5 targets — EXECUTES IMMEDIATELY with an automatic pre-snapshot first (dry_run=true previews).
    /// Español: DESTRUCTIVA quita permisos por nombre en cualquiera de los 5 destinos — se ejecuta YA con pre-snapshot automático antes (dry_run=true sólo muestra el preview).
    /// Ejemplo / Example: {"target_type":"channel","channel":"Lobby/Sub","names":["b_channel_create_temporary"]}
    #[tool(name = "perm_remove")]
    async fn perm_remove(
        &self,
        Parameters(args): Parameters<PermRemoveArgs>,
    ) -> Result<Json<DestructiveOutput>, ToolError> {
        if args.names.is_empty() {
            return Err(ToolError::new(
                "names cannot be empty / Spanish: la lista de nombres no puede quedar vacía"
                    .to_owned(),
            ));
        }
        // El destino se valida PRE-conexión (error visible sin tocar la red).
        let target_arg = args.resolved_target()?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let (op, preview) = perm_remove_plan(state.api(), state.catalog(), &args).await?;
        let arguments = json!({
            "target": &target_arg,
            "names": &args.names,
            "dry_run": args.dry_run,
        });
        let output = execute_with_audit(
            &ctx,
            &state,
            "perm_remove",
            arguments,
            DestructiveRequest {
                op,
                preview,
                warning: String::new(),
            },
            args.dry_run.unwrap_or(false),
        )
        .await?;
        Ok(Json(output))
    }

    /// English: create a privilege key for a SERVER group (kind must be "server"; G2 blocks protected targets).
    /// Español: crea una privilege key para un grupo de SERVIDOR (kind debe ser "server"; G2 bloquea los protegidos).
    #[tool(name = "token_create")]
    async fn token_create(
        &self,
        Parameters(args): Parameters<TokenCreateArgs>,
    ) -> Result<Json<TokenCreateOutput>, ToolError> {
        token_create_kind(args.kind)?;
        parsed_group(&args.group)?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        // Argumentos de auditoría SIN el valor del token (MINOR-7): en el
        // éxito lleva el grupo RESUELTO; en el fallo el grupo pedido tal
        // cual (pudo fallar antes de resolver).
        let arguments = token_create_audit_arguments(&args.group, &args.description);
        match token_create_core(state.api(), &args).await {
            Ok(output) => {
                // Auditoría fail-closed (la key YA existe si falla la
                // escritura del evento: el error lo dice explícitamente).
                let resolved = group_name(state.api(), GroupKind::Server, output.group_id)
                    .await
                    .unwrap_or_else(|| output.group_id.to_string());
                let resolved_args = token_create_audit_arguments(&resolved, &args.description);
                if let Err(error) = audit_event(
                    &state,
                    ctx.session_id(),
                    "token_create",
                    resolved_args,
                    AuditOutcome::Ok,
                ) {
                    return Err(ToolError::new(format!(
                        "{error} / Spanish: la privilege key SÍ se creó, pero la auditoría \
                         no se pudo escribir; revisa el directorio de datos del perfil"
                    )));
                }
                Ok(Json(output))
            }
            Err(error) => {
                // Best-effort: el modelo debe ver la causa REAL del fallo.
                let _ = audit_event(
                    &state,
                    ctx.session_id(),
                    "token_create",
                    arguments,
                    AuditOutcome::Err {
                        code: "tool_error".to_owned(),
                        message: error.message().to_owned(),
                    },
                );
                Err(error)
            }
        }
    }

    /// English: list privilege keys INCLUDING their token values — this is the owner's tool to hand out keys.
    /// Español: lista las privilege keys INCLUYENDO el valor del token — es la tool del dueño para repartir llaves.
    #[tool(name = "token_list", annotations(read_only_hint = true))]
    async fn token_list(&self) -> Result<Json<TokenListOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(token_list_core(state.api()).await?))
    }

    /// English: DESTRUCTIVE delete a privilege key by its exact value — EXECUTES IMMEDIATELY and is IRREVERSIBLE (no pre-snapshot: snapshots do NOT capture keys; the token value is server-generated and cannot be recreated); dry_run=true previews.
    /// Español: DESTRUCTIVA borra una privilege key por su valor exacto — se ejecuta YA y es IRREVERSIBLE (sin pre-snapshot: los snapshots NO capturan keys; el valor del token lo genera el servidor y no se puede recrear); dry_run=true sólo muestra el preview.
    #[tool(name = "token_delete")]
    async fn token_delete(
        &self,
        Parameters(args): Parameters<TokenDeleteArgs>,
    ) -> Result<Json<DestructiveOutput>, ToolError> {
        non_empty_name(&args.token, "token")?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let (op, preview) = token_delete_plan(state.api(), &args.token).await?;
        let arguments = json!({ "token": args.token, "dry_run": args.dry_run });
        let output = execute_with_audit(
            &ctx,
            &state,
            "token_delete",
            arguments,
            DestructiveRequest {
                op,
                preview,
                warning: TOKEN_DELETE_WARNING.to_owned(),
            },
            args.dry_run.unwrap_or(false),
        )
        .await?;
        Ok(Json(output))
    }

    /// English: DESTRUCTIVE edit virtualserver settings (validated keys) — EXECUTES IMMEDIATELY with an automatic pre-snapshot first (lockout vectors included; dry_run=true previews).
    /// Español: DESTRUCTIVA edita ajustes virtualserver (claves validadas) — se ejecuta YA con pre-snapshot automático antes (vectores de bloqueo incluidos; dry_run=true sólo muestra el preview).
    /// Ejemplo / Example: {"settings":{"virtualserver_name":"Mi servidor"}}
    #[tool(name = "server_edit")]
    async fn server_edit(
        &self,
        Parameters(args): Parameters<ServerEditArgs>,
    ) -> Result<Json<DestructiveOutput>, ToolError> {
        if args.settings.is_empty() {
            return Err(ToolError::new(
                "settings cannot be empty / Spanish: settings no puede quedar vacío".to_owned(),
            ));
        }
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let (op, preview) = server_edit_plan(state.api(), state.catalog(), &args).await?;
        let arguments = json!({ "settings": &args.settings, "dry_run": args.dry_run });
        let output = execute_with_audit(
            &ctx,
            &state,
            "server_edit",
            arguments,
            DestructiveRequest {
                op,
                preview,
                warning: String::new(),
            },
            args.dry_run.unwrap_or(false),
        )
        .await?;
        Ok(Json(output))
    }
}

#[cfg(test)]
mod tests {
    use bed_core::fake::FakeServer;
    use bed_core::guards::{GuardConfig, GuardedApi};
    use bed_core::model::ClientRef;
    use bed_core::planner::{PlanOp, PlanStep};
    use bed_core::snapshot::Snapshot;

    use super::*;
    use crate::tools::schema::test_support;
    use crate::tools::security::millis_of_name;
    use rmcp::schemars::SchemaGenerator;

    /// GuardConfig de espejo (igual que tests/tools_changes_core.rs):
    /// protegido [9], EDITOR cldbid 1 con grupos [9], SIN modo test.
    fn guard_config() -> GuardConfig {
        GuardConfig {
            protected_server_groups: vec![9],
            editor_cldbid: 1,
            editor_groups: vec![9],
            identity_security_level: 8,
            test_mode: false,
            test_prefix: "[mcp-test]".to_owned(),
        }
    }

    /// Directorio temporal único por test, borrado al soltarlo.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("el reloj avanza")
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "bot-edicion-changes-unit-{tag}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("crear directorio temporal");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        /// Nombres de los ficheros `.json` del directorio, ordenados.
        fn files(&self) -> Vec<String> {
            let mut files: Vec<String> = std::fs::read_dir(&self.0)
                .expect("leer dir")
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            files.sort();
            files
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `execute_op` de una op simple: ejecuta, escribe EXACTAMENTE un
    /// `auto-*.json` ANTES (pre-snapshot del ANTES) y la salida nombra el
    /// fichero. (Fase 5 §A: bajo el cerrojo de la env del flag para no ver
    /// un modo `minimal` filtrado por otro test que la fije.)
    #[tokio::test]
    async fn destructiva_simple_ejecuta_y_deja_auto_snapshot() {
        let _guard = presnapshot_env_lock().lock().await;
        let fake = FakeServer::new();
        let api = GuardedApi::new(fake.clone(), guard_config());
        let dir = TempDir::new("simple-auto");
        // Víctima + inocente (creadas vía la API guardada).
        let victima = api
            .create_channel("[mcp-test] victima", None, &ChannelProps::default())
            .await
            .expect("crear victima");
        api.create_channel("[mcp-test] inocente", None, &ChannelProps::default())
            .await
            .expect("crear inocente");

        let (op, preview) = channel_delete_plan(
            &api,
            &ChannelRef::parse(&victima.to_string()).unwrap(),
            false,
        )
        .await
        .expect("plan");
        assert_eq!(preview["op"], "channel_delete");
        assert_eq!(
            op,
            PendingOp::ChannelDelete {
                cid: victima,
                name: "[mcp-test] victima".to_owned(),
                force: false
            }
        );

        let out = execute_op(&api, &op, dir.path()).await.expect("ejecutar");
        assert_eq!(out.result["deleted"], true);
        assert_eq!(out.result["cid"], victima);
        let files = dir.files();
        assert_eq!(files.len(), 1, "sólo el pre-snapshot: {files:?}");
        assert!(
            files[0].starts_with("auto-") && files[0].ends_with(".json"),
            "auto-<millis>-<seq>.json: {files:?}"
        );
        assert_eq!(out.auto_snapshot.as_deref(), Some(files[0].as_str()));
        // El pre-snapshot es del ANTES (la víctima aún existe en él).
        let before = Snapshot::from_json(
            &std::fs::read_to_string(dir.path().join(&files[0])).expect("leer pre-snapshot"),
        )
        .expect("parsear pre-snapshot");
        assert!(before.channels.iter().any(|c| c.cid == victima));

        // La víctima desapareció del servidor; el inocente sigue.
        let channels = api.channels().await.expect("channels");
        assert!(!channels.iter().any(|c| c.cid == victima));
        assert!(channels.iter().any(|c| c.name == "[mcp-test] inocente"));
    }

    /// `run_destructive` con `dry_run=true`: preview SIN efectos, SIN
    /// snapshot y SIN resultado.
    #[tokio::test]
    async fn dry_run_no_ejecuta_ni_escribe_snapshot() {
        let fake = FakeServer::new();
        let api = GuardedApi::new(fake.clone(), guard_config());
        let dir = TempDir::new("dry-run");
        let cid = api
            .create_channel("[mcp-test] quedo", None, &ChannelProps::default())
            .await
            .expect("crear");

        let (op, preview) =
            channel_delete_plan(&api, &ChannelRef::parse(&cid.to_string()).unwrap(), false)
                .await
                .expect("plan");
        let out = run_destructive(
            &api,
            DestructiveRequest {
                op,
                preview,
                warning: String::new(),
            },
            true,
            dir.path(),
        )
        .await
        .expect("dry-run");

        assert!(!out.executed, "dry_run no ejecuta");
        assert!(out.result.is_none(), "sin resultado: {out:?}");
        assert!(out.auto_snapshot.is_none(), "sin snapshot: {out:?}");
        assert!(out.note.contains("DRY-RUN"), "nota: {}", out.note);
        assert!(dir.files().is_empty(), "nada escrito: {:?}", dir.files());
        assert!(
            api.channels()
                .await
                .expect("channels")
                .iter()
                .any(|c| c.cid == cid),
            "el canal SIGUE ahí"
        );
    }

    /// G1 (borrar el canal por defecto): error visible, estado intacto y
    /// NINGÚN auto-snapshot (el guard es pre-flight: nada llegó al server,
    /// el fichero recién escrito se retira).
    #[tokio::test]
    async fn g1_bloquea_el_borrado_del_default_sin_auto_snapshot() {
        let _guard = presnapshot_env_lock().lock().await;
        let fake = FakeServer::new();
        let api = GuardedApi::new(fake.clone(), guard_config());
        let dir = TempDir::new("g1-default");

        let (op, _preview) =
            channel_delete_plan(&api, &ChannelRef::parse("Default Channel").unwrap(), true)
                .await
                .expect("el plan se construye: sólo lecturas");

        let err = execute_op(&api, &op, dir.path())
            .await
            .expect_err("G1 bloquea");
        assert!(err.to_string().contains("G1"), "err: {err}");
        assert!(dir.files().is_empty(), "sin snapshot: {:?}", dir.files());
        assert!(
            api.channels()
                .await
                .expect("channels")
                .iter()
                .any(|c| c.props.flag_default == Some(true)),
            "el canal por defecto sigue"
        );
    }

    /// G2 (borrar el grupo protegido sgid 9): error visible, grupo intacto,
    /// sin auto-snapshot.
    #[tokio::test]
    async fn g2_bloquea_el_borrado_del_protegido_sin_auto_snapshot() {
        let _guard = presnapshot_env_lock().lock().await;
        let fake = FakeServer::new();
        let api = GuardedApi::new(fake.clone(), guard_config());
        let dir = TempDir::new("g2-protegido");

        let (op, _preview) = group_delete_plan(
            &api,
            GroupKind::Server,
            &GroupRef::parse("9").unwrap(),
            true,
        )
        .await
        .expect("el plan se construye");

        let err = execute_op(&api, &op, dir.path())
            .await
            .expect_err("G2 bloquea");
        assert!(err.to_string().contains("G2"), "err: {err}");
        assert!(dir.files().is_empty(), "sin snapshot: {:?}", dir.files());
        assert!(
            api.server_groups()
                .await
                .expect("groups")
                .iter()
                .any(|g| g.id == 9),
            "el grupo protegido sigue"
        );
    }

    /// Una op [`PendingOp::Plan`] se ejecuta con el
    /// [`bed_core::executor::Executor`] — incluido el pre-snapshot
    /// automático `auto-<millis>.json`, que refleja el estado ANTES de
    /// ejecutar nada. Executor sobre FakeServer: `inner`/`admin` se
    /// componen de la MISMA vista guardada (ver `execute_plan_op`).
    #[tokio::test]
    async fn plan_op_se_ejecuta_con_executor_y_pre_snapshot() {
        let fake = FakeServer::new();
        let api = GuardedApi::new(fake.clone(), guard_config());
        let dir = TempDir::new("plan-op");
        const CH: &str = "[mcp-test] 55 plan op";
        let plan = ChangePlan {
            plan_id: "unit".to_owned(),
            plan_hash: "unit".to_owned(),
            created_at: 0,
            steps: vec![PlanStep {
                id: 0,
                op: PlanOp::CreateChannel {
                    path: CH.to_owned(),
                    parent_path: None,
                    name: CH.to_owned(),
                    props: ChannelProps {
                        flag_permanent: Some(true),
                        ..ChannelProps::default()
                    },
                },
                entity: CH.to_owned(),
                destructive: false,
            }],
            warnings: Vec::new(),
        };
        let op = PendingOp::Plan { plan: plan.clone() };

        let out = execute_op(&api, &op, dir.path())
            .await
            .expect("aplicar el plan multi-paso");

        // Reporte serializado: TODO aplicado, sin fallos, con el id creado.
        assert!(out.result["failed"].is_null(), "{}", out.result);
        assert_eq!(
            out.result["applied"].as_array().map(Vec::len),
            Some(plan.steps.len())
        );
        assert_eq!(
            out.result["applied"][0]["created_ids"][0]["name"],
            json!(CH)
        );
        // El canal existe AHORA.
        assert!(
            api.channels()
                .await
                .expect("channels")
                .iter()
                .any(|c| c.name == CH)
        );

        // Pre-snapshot: UN fichero auto-*.json con el estado ANTES, y la
        // salida lo nombra.
        let mut files = dir.files();
        files.sort();
        assert_eq!(files.len(), 1, "sólo el pre-snapshot: {files:?}");
        assert!(
            files[0].starts_with("auto-") && files[0].ends_with(".json"),
            "nombre auto-<millis>-<seq>.json: {files:?}"
        );
        assert_eq!(out.auto_snapshot.as_deref(), Some(files[0].as_str()));
        let before = Snapshot::from_json(
            &std::fs::read_to_string(dir.path().join(&files[0])).expect("leer pre-snapshot"),
        )
        .expect("parsear pre-snapshot");
        assert!(
            before.channels.iter().all(|c| c.name != CH),
            "el pre-snapshot es del ANTES"
        );
    }

    /// MINOR-4 (TOCTOU del review): dos llamadas del helper seguidas —el
    /// mismo milisegundo del reloj o no— producen nombres DISTINTOS (seq por
    /// proceso) y ambos parsean al millis del nombre: el orden cronológico
    /// de `snapshot_list` se conserva y el segundo rename jamás pisa al
    /// primero.
    #[test]
    fn fresh_snapshot_path_da_nombres_distintos_con_el_mismo_millis() {
        let dir = TempDir::new("fresh-seq");
        let a = fresh_snapshot_path(dir.path(), "auto-");
        let b = fresh_snapshot_path(dir.path(), "auto-");
        assert_ne!(a, b, "dos llamadas seguidas: nombres distintos");

        let (name_a, name_b) = (
            a.file_name().unwrap().to_string_lossy().into_owned(),
            b.file_name().unwrap().to_string_lossy().into_owned(),
        );
        assert!(
            name_a.starts_with("auto-") && name_a.ends_with(".json"),
            "{name_a}"
        );
        assert!(
            name_b.starts_with("auto-") && name_b.ends_with(".json"),
            "{name_b}"
        );

        // Ambos nombres parsean a un millis válido, en orden no decreciente
        // (si el reloj no cruzó de milisegundo, son el MISMO millis).
        let (millis_a, millis_b) = (
            millis_of_name(&name_a).expect("millis de a"),
            millis_of_name(&name_b).expect("millis de b"),
        );
        assert!(millis_a > 0 && millis_b > 0, "{name_a} / {name_b}");
        assert!(
            millis_b >= millis_a,
            "orden cronológico: {name_a} ({millis_a}) → {name_b} ({millis_b})"
        );

        // El prefijo manual ("") también lleva seq y sigue parseando.
        let manual = fresh_snapshot_path(dir.path(), "");
        let name = manual.file_name().unwrap().to_string_lossy().into_owned();
        assert!(millis_of_name(&name).is_some(), "{name}");
        assert!(!name.starts_with("auto-"), "manual sin el prefijo: {name}");
    }

    // ---- Fase 5 §A: pre-snapshot PARCIAL (flag + restore de un parcial) ----

    /// Cerrojo para tocar `BOT_EDICION_PRESNAPSHOT` desde los tests (misma
    /// receta que `perf_env_lock`): mutar la env no es thread-safe y los
    /// tests corren en paralelo — los que EJECUTAN ops destructivas lo toman
    /// para no ver un modo `minimal` filtrado por otro que lo esté fijando.
    /// `tokio::sync::Mutex` a propósito: el flag test lo sostiene A TRAVÉS
    /// de un `await`.
    fn presnapshot_env_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    /// Fija/restaura la env del flag durante un test (RAII: un panic a mitad
    /// no filtra `minimal` al resto del binario). Usar BAJO
    /// [`presnapshot_env_lock`].
    struct PresnapshotEnv;

    impl PresnapshotEnv {
        /// Deja la env SIN el flag (modo full explícito para el test).
        fn full() -> Self {
            unsafe { std::env::remove_var(PRESNAPSHOT_ENV) };
            Self
        }

        /// Fija `BOT_EDICION_PRESNAPSHOT=minimal`.
        fn minimal() -> Self {
            unsafe { std::env::set_var(PRESNAPSHOT_ENV, "minimal") };
            Self
        }
    }

    impl Drop for PresnapshotEnv {
        fn drop(&mut self) {
            unsafe { std::env::remove_var(PRESNAPSHOT_ENV) };
        }
    }

    /// Sólo el valor EXACTO `minimal` (tras recortar) activa el modo parcial;
    /// ausente/vacío/`full`/cualquier otra grafía → Full (fail-safe).
    #[test]
    fn presnapshot_mode_solo_el_valor_exacto_minimal() {
        use super::PreSnapshotMode as M;
        assert_eq!(presnapshot_mode_from(None), M::Full, "ausente → full");
        assert_eq!(presnapshot_mode_from(Some("")), M::Full);
        assert_eq!(presnapshot_mode_from(Some("  ")), M::Full);
        assert_eq!(presnapshot_mode_from(Some("full")), M::Full);
        assert_eq!(presnapshot_mode_from(Some("FULL")), M::Full);
        assert_eq!(presnapshot_mode_from(Some("Minimal")), M::Full, "estricto");
        assert_eq!(
            presnapshot_mode_from(Some("parcial")),
            M::Full,
            "desconocido"
        );
        assert_eq!(presnapshot_mode_from(Some("minimal")), M::Minimal);
        assert_eq!(
            presnapshot_mode_from(Some(" minimal ")),
            M::Minimal,
            "recorta"
        );
    }

    /// `PendingOp::capture_scope` mapea CADA op a su rebanada (Fase 5 §A):
    /// los ids/nombres ya resueltos viajan al ámbito; `Plan` → Full (el
    /// executor captura SIEMPRE full).
    #[test]
    fn pending_op_capture_scope_mapea_cada_op() {
        use bed_core::snapshot::CaptureScope as S;
        assert_eq!(
            PendingOp::ChannelDelete {
                cid: 7,
                name: "x".into(),
                force: false
            }
            .capture_scope(),
            S::ChannelDelete { cid: 7 }
        );
        assert_eq!(
            PendingOp::GroupDelete {
                kind: GroupKind::Channel,
                id: 13,
                name: "Operator".into(),
                force: false
            }
            .capture_scope(),
            S::GroupDelete {
                kind: GroupKind::Channel,
                id: 13,
                name: "Operator".into()
            }
        );
        assert_eq!(
            PendingOp::GroupRemoveClient {
                sgid: 20,
                group_name: "VIP".into(),
                cldbid: 2,
                nickname: "Alicia".into()
            }
            .capture_scope(),
            S::GroupRemoveClient {
                sgid: 20,
                name: "VIP".into()
            }
        );
        assert_eq!(
            PendingOp::PermRemove {
                target: PermTarget::Client { cldbid: 5 },
                names: vec!["b_video_screen".into()],
            }
            .capture_scope(),
            S::PermRemove {
                target: PermTarget::Client { cldbid: 5 },
                names: vec!["b_video_screen".into()],
            }
        );
        assert_eq!(
            PendingOp::TokenDelete {
                token: "t".into(),
                kind: GroupKind::Server,
                group_id: 9,
                description: String::new(),
            }
            .capture_scope(),
            S::TokenDelete
        );
        assert_eq!(
            PendingOp::ServerEdit {
                props: BTreeMap::new(),
            }
            .capture_scope(),
            S::ServerEdit
        );
        assert_eq!(
            PendingOp::Plan { plan: plan_vacio() }.capture_scope(),
            S::Full,
            "los planes multi-paso capturan SIEMPRE full (executor)"
        );
    }

    /// Plan mínimo determinista para el mapping de ámbito.
    fn plan_vacio() -> ChangePlan {
        ChangePlan {
            plan_id: "unit".to_owned(),
            plan_hash: "unit".to_owned(),
            created_at: 0,
            steps: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// El flag por env: sin la env (default) el auto-snapshot es COMPLETO
    /// (`scope` ausente); con `minimal` es la REBANADA (scope +
    /// `server_groups[0]`, resto vacío) y la op se ejecuta IGUAL.
    #[tokio::test]
    async fn flag_presnapshot_minimal_escribe_rebanada_y_default_escribe_full() {
        let _guard = presnapshot_env_lock().lock().await;
        let fake = FakeServer::new();
        fake.add_group(bed_core::model::Group {
            kind: GroupKind::Server,
            id: 20,
            name: "[mcp-test] VIP".into(),
            type_: Some(1),
        });
        fake.add_client(ClientRef {
            cldbid: 2,
            clid: Some(2),
            nickname: "Alicia".into(),
            uid: None,
            server_groups: vec![20],
            channel_group: None,
            channel: None,
        });
        let api = GuardedApi::new(fake.clone(), guard_config());
        let dir = TempDir::new("flag-presnapshot");
        let op = PendingOp::GroupRemoveClient {
            sgid: 20,
            group_name: "[mcp-test] VIP".to_owned(),
            cldbid: 2,
            nickname: "Alicia".to_owned(),
        };

        // Default (sin la env): captura COMPLETA — scope ausente, árbol de
        // canales y grupos enteros.
        let _env = PresnapshotEnv::full();
        let out = execute_op(&api, &op, dir.path())
            .await
            .expect("ejecutar (full)");
        let full = leer_snapshot(&dir, out.auto_snapshot.as_deref().expect("nombre full"));
        assert_eq!(full.scope, None, "el full histórico no escribe scope");
        assert!(!full.channels.is_empty(), "full: canales presentes");
        assert!(full.server_groups.len() > 1, "full: grupos presentes");
        assert!(
            !api.server_groups_by_client(2)
                .await
                .expect("grupos de Alicia")
                .contains(&20),
            "la op se ejecutó igual"
        );
        // Repone a Alicia para repetir la op en modo minimal.
        api.set_server_group_member(20, 2, true)
            .await
            .expect("reponer a Alicia");

        // minimal: SOLO la rebanada.
        let _env = PresnapshotEnv::minimal();
        let out = execute_op(&api, &op, dir.path())
            .await
            .expect("ejecutar (minimal)");
        let partial = leer_snapshot(&dir, out.auto_snapshot.as_deref().expect("nombre minimal"));
        assert_eq!(
            partial.scope.as_deref(),
            Some("minimal:group_remove_client")
        );
        assert_eq!(partial.server_groups.len(), 1);
        assert_eq!(partial.server_groups[0].id, 20);
        assert_eq!(partial.server_groups[0].name, "[mcp-test] VIP");
        // La rebanada es del ANTES (Alicia aún era miembro)…
        assert_eq!(partial.server_groups[0].members.len(), 1);
        assert_eq!(partial.server_groups[0].members[0].cldbid, 2);
        // …y las secciones masivas NO se capturan.
        assert!(partial.channels.is_empty());
        assert!(partial.channel_groups.is_empty());
        assert!(partial.assignments.is_empty());
        assert!(partial.client_perms.is_empty());
        assert!(partial.channel_client_perms.is_empty());
        // La op SÍ se ejecutó (el modo del pre-snapshot no la cambia).
        assert!(
            !api.server_groups_by_client(2)
                .await
                .expect("grupos de Alicia")
                .contains(&20),
            "la op se ejecutó también en minimal"
        );
    }

    /// Carga el snapshot `auto-*.json` de `dir` (para inspeccionar qué
    /// escribió `write_auto_snapshot`).
    fn leer_snapshot(dir: &TempDir, name: &str) -> Snapshot {
        Snapshot::from_json(
            &std::fs::read_to_string(dir.path().join(name))
                .unwrap_or_else(|e| panic!("leer {name}: {e}")),
        )
        .unwrap_or_else(|e| panic!("parsear {name}: {e}"))
    }

    /// Restaurar un snapshot `minimal:group_remove_client` REASIGNA la
    /// membresía quitada y NO toca nada más (FakeServer, sin red): el flujo
    /// completo de `snapshot_restore` (cargar → current → [`restore_target`]
    /// → diff → plan → ejecutar con el Executor), comprobado contra una
    /// captura full del estado BASE.
    #[tokio::test]
    async fn restore_de_un_minimal_group_remove_client_reasigna_y_no_toca_nada_mas() {
        use bed_core::diff::diff as diff_snapshots;
        use bed_core::planner::plan_from_diff;
        use bed_core::snapshot::restore_target;

        let fake = FakeServer::new();
        // Grupo no protegido (el 9 sí: G2/G3 intactos) con dos miembros y un
        // permiso; un canal con permisos para asegurar que nada más se toca.
        fake.add_group(bed_core::model::Group {
            kind: GroupKind::Server,
            id: 20,
            name: "[mcp-test] VIP".into(),
            type_: Some(1),
        });
        fake.add_client(ClientRef {
            cldbid: 2,
            clid: Some(2),
            nickname: "Alicia".into(),
            uid: None,
            server_groups: vec![20],
            channel_group: None,
            channel: None,
        });
        fake.add_client(ClientRef {
            cldbid: 3,
            clid: Some(3),
            nickname: "Dana".into(),
            uid: None,
            server_groups: vec![20],
            channel_group: None,
            channel: None,
        });
        fake.set_perms(
            PermTarget::ServerGroup { sgid: 20 },
            vec![bed_core::model::PermEntry {
                name: "i_client_talk_power".into(),
                id: None,
                value: PermValue::Int(25),
                negated: false,
                skip: false,
            }],
        );
        fake.add_channel(Channel {
            cid: 30,
            parent: None,
            order: None,
            name: "[mcp-test] Sala".into(),
            props: ChannelProps {
                flag_permanent: Some(true),
                topic: Some("[mcp-test] tema".into()),
                ..ChannelProps::default()
            },
        });
        fake.set_perms(
            PermTarget::Channel { cid: 30 },
            vec![bed_core::model::PermEntry {
                name: "i_channel_needed_talk_power".into(),
                id: None,
                value: PermValue::Int(10),
                negated: false,
                skip: false,
            }],
        );
        let api = GuardedApi::new(fake.clone(), guard_config());
        let dir = TempDir::new("restore-minimal");

        // Estado BASE (pre-op): la captura final debe ser IGUAL a ésta.
        let mut before = capture(&api).await.expect("baseline");
        before.captured_at = 0;

        // 1) Pre-snapshot PARCIAL de la op (lo que escribe el flag minimal)
        //    a disco, con el mismo nombre auto-<millis>-<seq>.json.
        let partial = capture_scoped(
            &api,
            &CaptureScope::GroupRemoveClient {
                sgid: 20,
                name: "[mcp-test] VIP".to_owned(),
            },
        )
        .await
        .expect("parcial");
        assert_eq!(
            partial.scope.as_deref(),
            Some("minimal:group_remove_client")
        );
        let path = fresh_snapshot_path(dir.path(), "auto-");
        atomic_write(&path, partial.to_json().expect("json").as_bytes())
            .expect("escribir el parcial");

        // 2) La destructiva: quitar a Alicia del grupo.
        api.set_server_group_member(20, 2, false)
            .await
            .expect("quitar a Alicia");
        assert!(
            !api.server_groups_by_client(2)
                .await
                .expect("grupos de Alicia")
                .contains(&20),
            "Alicia fuera del grupo"
        );

        // 3) RESTORE del parcial (el camino de snapshot_restore con el
        //    lift): cargar → capturar current → restore_target → diff →
        //    plan (guards estáticos en la construcción).
        let target = Snapshot::from_json(&std::fs::read_to_string(&path).expect("leer el parcial"))
            .expect("parsear el parcial");
        let current = capture(&api).await.expect("current");
        let lifted = restore_target(&current, &target);
        let delta = diff_snapshots(&current, &lifted);
        let plan = plan_from_diff(&delta, &current, &guard_config()).expect("plan del restore");
        // El plan SOLO re-añade la membresía quitada: UN paso, nada más.
        assert_eq!(plan.steps.len(), 1, "plan: {}", plan.render());
        assert!(
            matches!(plan.steps[0].op, PlanOp::AddGroupMember { .. }),
            "el único paso re-asigna la membresía: {}",
            plan.render()
        );

        // 4) Ejecutarlo por el camino REAL (PendingOp::Plan → Executor, con
        //    SU pre-snapshot full — como hace snapshot_restore).
        execute_op(&api, &PendingOp::Plan { plan }, dir.path())
            .await
            .expect("restaurar");

        // 5) Alicia vuelve al grupo…
        let groups = api
            .server_groups_by_client(2)
            .await
            .expect("grupos de Alicia");
        assert!(groups.contains(&20), "Alicia re-asignada: {groups:?}");
        // …y NADA más cambió: la captura post-restore ES la base (salvo el
        // reloj): mismos canales, grupos, permisos y membresías.
        let mut after = capture(&api).await.expect("post-restore");
        after.captured_at = 0;
        assert_eq!(before, after, "sólo la rebanada se restauró");
    }

    // ---- resolve_target: forma plana + legado tolerante (T2) ----

    /// Los 5 niveles en forma plana (uno por nivel de destino).
    #[test]
    fn resolve_target_acepta_los_5_niveles_planos() {
        assert_eq!(
            resolve_target(Some(TargetType::ServerGroup), Some("VIP"), None, None, None)
                .expect("server_group"),
            PermTargetArg::ServerGroup {
                group: "VIP".to_owned()
            }
        );
        assert_eq!(
            resolve_target(Some(TargetType::ChannelGroup), Some("13"), None, None, None)
                .expect("channel_group"),
            PermTargetArg::ChannelGroup {
                group: "13".to_owned()
            }
        );
        assert_eq!(
            resolve_target(Some(TargetType::Channel), None, Some("Lobby"), None, None)
                .expect("channel"),
            PermTargetArg::Channel {
                channel: "Lobby".to_owned()
            }
        );
        assert_eq!(
            resolve_target(Some(TargetType::Client), None, None, Some("12"), None).expect("client"),
            PermTargetArg::Client {
                client: "12".to_owned()
            }
        );
        assert_eq!(
            resolve_target(
                Some(TargetType::ChannelClient),
                None,
                Some("Lobby"),
                Some("12"),
                None
            )
            .expect("channel_client"),
            PermTargetArg::ChannelClient {
                channel: "Lobby".to_owned(),
                client: "12".to_owned()
            }
        );
    }

    /// Falta un campo exigido → el error LO NOMBRA, con ejemplo correcto;
    /// con campos planos pero sin `target_type`, el error nombra
    /// `target_type`.
    #[test]
    fn resolve_target_nombra_lo_que_falta() {
        let err = resolve_target(Some(TargetType::ServerGroup), None, None, None, None)
            .expect_err("server_group sin group");
        assert!(err.message().contains("'group'"), "msg: {}", err.message());
        assert!(
            err.message().contains("server_group"),
            "nombra el nivel: {}",
            err.message()
        );
        assert!(
            err.message().contains("VIP"),
            "con ejemplo correcto: {}",
            err.message()
        );

        let err = resolve_target(
            Some(TargetType::ChannelClient),
            None,
            Some("Lobby"),
            None,
            None,
        )
        .expect_err("channel_client sin client");
        assert!(err.message().contains("'client'"), "msg: {}", err.message());

        let err = resolve_target(None, Some("VIP"), None, None, None)
            .expect_err("campos planos sin target_type");
        assert!(
            err.message().contains("'target_type'"),
            "msg: {}",
            err.message()
        );
    }

    /// Mezclar forma plana y legado → error con AMBOS ejemplos JSON.
    #[test]
    fn resolve_target_rechaza_las_formas_mezcladas() {
        let legacy = json!({"client": {"client": "12"}});
        let err = resolve_target(
            Some(TargetType::ServerGroup),
            Some("VIP"),
            None,
            None,
            Some(&legacy),
        )
        .expect_err("mezcla");
        assert!(
            err.message().contains("do not mix"),
            "msg: {}",
            err.message()
        );
        assert!(
            err.message().contains("target_type"),
            "ejemplo plano presente: {}",
            err.message()
        );
        assert!(
            err.message().contains("\"target\""),
            "ejemplo legado presente: {}",
            err.message()
        );
    }

    /// LEGADO: objeto anidado (regresión), string con JSON dentro y la
    /// forma antigua de `perm_list` (`{"type": …}`) siguen funcionando.
    #[test]
    fn resolve_target_acepta_el_legado_en_todas_sus_formas() {
        let objeto = json!({"server_group": {"group": "VIP"}});
        assert_eq!(
            resolve_target(None, None, None, None, Some(&objeto)).expect("objeto"),
            PermTargetArg::ServerGroup {
                group: "VIP".to_owned()
            }
        );

        let string = json!(r#"{"channel": {"channel": "Lobby"}}"#);
        assert_eq!(
            resolve_target(None, None, None, None, Some(&string)).expect("string JSON"),
            PermTargetArg::Channel {
                channel: "Lobby".to_owned()
            }
        );

        let antiguo = json!({"type": "channel_client", "channel": "Lobby", "client": "12"});
        assert_eq!(
            resolve_target(None, None, None, None, Some(&antiguo))
                .expect("forma antigua de perm_list"),
            PermTargetArg::ChannelClient {
                channel: "Lobby".to_owned(),
                client: "12".to_owned()
            }
        );
    }

    /// Legado roto (string NO JSON / forma desconocida) y llamada sin nada:
    /// errores visibles y explicativos.
    #[test]
    fn resolve_target_errores_de_legado_y_sin_nada() {
        let err = resolve_target(None, None, None, None, Some(&json!("{{{ nope")))
            .expect_err("string no JSON");
        assert!(
            err.message().contains("not valid JSON"),
            "msg: {}",
            err.message()
        );
        assert!(
            err.message().contains("target_type"),
            "incluye el ejemplo plano: {}",
            err.message()
        );

        let err = resolve_target(None, None, None, None, Some(&json!({"grupo": "VIP"})))
            .expect_err("forma desconocida");
        for clave in [
            "server_group",
            "channel_group",
            "channel",
            "client",
            "channel_client",
        ] {
            assert!(
                err.message().contains(clave),
                "lista '{clave}': {}",
                err.message()
            );
        }
        // 0.2.1: el error del legado roto también enseña la forma PLANA
        // (el fallo plausible es anidar la plana dentro de `target`).
        assert!(
            err.message().contains("target_type"),
            "incluye el ejemplo plano: {}",
            err.message()
        );
        assert!(
            err.message().contains("\"target\""),
            "incluye el ejemplo legado: {}",
            err.message()
        );

        let err = resolve_target(None, None, None, None, None).expect_err("sin destino");
        assert!(
            err.message().contains("missing the permission target"),
            "msg: {}",
            err.message()
        );
    }

    /// T2: la forma PLANA completa se deserializa con valores tolerantes
    /// (`"value": "1"`, `"negated": "true"`, `"dry_run": "true"`).
    #[test]
    fn perm_args_plano_deserializa_con_valores_tolerantes() {
        let set: PermSetArgs = serde_json::from_value(json!({
            "target_type": "server_group",
            "group": "VIP",
            "perms": [
                {"name": "b_channel_create_temporary", "value": "1", "negated": "true"}
            ],
        }))
        .expect("args planos de perm_set");
        assert_eq!(set.target_type, Some(TargetType::ServerGroup));
        assert_eq!(set.group.as_deref(), Some("VIP"));
        assert_eq!(set.perms[0].value, 1);
        assert!(set.perms[0].negated);
        assert!(set.target.is_none(), "sin forma legado");

        let remove: PermRemoveArgs = serde_json::from_value(json!({
            "target_type": "channel",
            "channel": "Lobby",
            "names": ["b_channel_create_temporary"],
            "dry_run": "true",
        }))
        .expect("args planos de perm_remove");
        assert_eq!(remove.target_type, Some(TargetType::Channel));
        assert_eq!(remove.channel.as_deref(), Some("Lobby"));
        assert_eq!(remove.dry_run, Some(true));
    }

    /// T2: LEGADO — el `target` anidado (objeto y string JSON) sigue
    /// deserializando (regresión) y NO aparece en el esquema publicado.
    #[test]
    fn perm_args_legado_deserializa_y_no_esta_en_el_esquema() {
        let objeto: PermSetArgs = serde_json::from_value(json!({
            "target": {"server_group": {"group": "VIP"}},
            "perms": [{"name": "b_channel_create_temporary", "value": 1}],
        }))
        .expect("legado objeto");
        assert_eq!(
            objeto.resolved_target().expect("destino legado objeto"),
            PermTargetArg::ServerGroup {
                group: "VIP".to_owned()
            }
        );

        let string: PermSetArgs = serde_json::from_value(json!({
            "target": r#"{"client": {"client": "12"}}"#,
            "perms": [{"name": "b_channel_create_temporary", "value": 1}],
        }))
        .expect("legado string JSON");
        assert_eq!(
            string.resolved_target().expect("destino legado string"),
            PermTargetArg::Client {
                client: "12".to_owned()
            }
        );

        // El esquema publicado NO lleva el campo legado.
        let schema = SchemaGenerator::default().into_root_schema_for::<PermSetArgs>();
        let schema = serde_json::to_value(&schema).expect("esquema serializable");
        let props = schema["properties"].as_object().expect("propiedades");
        assert!(
            !props.contains_key("target"),
            "el legado NO se publica: {props:?}"
        );
        for esperada in ["target_type", "group", "channel", "client", "perms"] {
            assert!(
                props.contains_key(esperada),
                "falta '{esperada}': {props:?}"
            );
        }
    }

    // ---- anti-drift: esquema publicado ↔ Args reales (0.2.1) ----
    //
    // El `JsonSchema` de `PermSetArgs`/`PermRemoveArgs` DELEGA en los
    // structs espejo (`PermSetArgsSchema`/`PermRemoveArgsSchema`): no hay
    // esquema "natural" del Args contra el que comparar, así que el
    // mecanismo es ROUND-TRIP contra el esquema PUBLICADO por el router
    // (helpers compartidos con read.rs en
    // `crate::tools::schema::test_support`):
    //
    // 1. un JSON poblado con TODAS las properties publicadas deserializa
    //    con el Args real, con los campos planos en `Some`;
    // 2. REQUIRED-ness en ambos sentidos: quitar del JSON una propiedad
    //    `required` del espejo RECHAZA la deserialización, y quitar una NO
    //    `required` NO la rechaza (`test_support::drift_requiredness`);
    // 3. el Args serializado POPULADO (todas sus claves) sólo puede contener
    //    properties publicadas + el legado `target`: añadir/renombrar un
    //    campo del Args sin tocar el espejo ROMPE el test con el nombre del
    //    campo (`test_support::drift_campos_publicados`; el paso usa
    //    `Serialize` del Args como lista real de campos — los `None` se
    //    saltan por `skip_serializing_if`, así que la instancia va populada
    //    entera).

    /// Anti-drift `perm_set` (0.2.1): el esquema publicado y [`PermSetArgs`]
    /// describen exactamente lo mismo (mecanismo arriba).
    #[test]
    fn drift_perm_set_esquema_publicado_vs_args() {
        const TOOL: &str = "perm_set";
        let schema = test_support::esquema_publicado(TOOL);
        let requeridos = test_support::requeridos(&schema);
        let completo = test_support::poblado_de(&schema);

        // 1) El JSON poblado deserializa con el Args real y TODOS los
        //    campos planos llegan en `Some` (el legado, que no se publica,
        //    queda vacío).
        let args: PermSetArgs = serde_json::from_value(completo.clone())
            .expect("el esquema publicado deserializa con PermSetArgs");
        assert!(args.target_type.is_some(), "target_type: {args:?}");
        assert!(args.group.is_some(), "group: {args:?}");
        assert!(args.channel.is_some(), "channel: {args:?}");
        assert!(args.client.is_some(), "client: {args:?}");
        assert!(!args.perms.is_empty(), "perms: {args:?}");
        assert!(args.target.is_none(), "el legado no se publica: {args:?}");

        // 2) REQUIRED-ness espejo→serde, en ambos sentidos.
        test_support::drift_requiredness::<PermSetArgs>(
            TOOL,
            &completo,
            &test_support::propiedades(&schema),
            &requeridos,
        );

        // 3) Campos del Args que el esquema no publica → fallo con nombre.
        let poblado = serde_json::to_value(PermSetArgs {
            target_type: Some(TargetType::Client),
            group: Some("x".to_owned()),
            channel: Some("x".to_owned()),
            client: Some("x".to_owned()),
            target: Some(json!({})),
            perms: vec![PermEntryArg::default()],
        })
        .expect("PermSetArgs serializa");
        test_support::drift_campos_publicados(TOOL, &poblado, &["target"]);
    }

    /// Anti-drift `perm_remove` (0.2.1): ídem con [`PermRemoveArgs`].
    #[test]
    fn drift_perm_remove_esquema_publicado_vs_args() {
        const TOOL: &str = "perm_remove";
        let schema = test_support::esquema_publicado(TOOL);
        let requeridos = test_support::requeridos(&schema);
        let completo = test_support::poblado_de(&schema);

        let args: PermRemoveArgs = serde_json::from_value(completo.clone())
            .expect("el esquema publicado deserializa con PermRemoveArgs");
        assert!(args.target_type.is_some(), "target_type: {args:?}");
        assert!(args.group.is_some(), "group: {args:?}");
        assert!(args.channel.is_some(), "channel: {args:?}");
        assert!(args.client.is_some(), "client: {args:?}");
        assert_eq!(args.names, vec!["x".to_owned()], "names: {args:?}");
        assert_eq!(args.dry_run, Some(true), "dry_run: {args:?}");
        assert!(args.target.is_none(), "el legado no se publica: {args:?}");

        test_support::drift_requiredness::<PermRemoveArgs>(
            TOOL,
            &completo,
            &test_support::propiedades(&schema),
            &requeridos,
        );

        let poblado = serde_json::to_value(PermRemoveArgs {
            target_type: Some(TargetType::Client),
            group: Some("x".to_owned()),
            channel: Some("x".to_owned()),
            client: Some("x".to_owned()),
            target: Some(json!({})),
            names: vec!["x".to_owned()],
            dry_run: Some(true),
        })
        .expect("PermRemoveArgs serializa");
        test_support::drift_campos_publicados(TOOL, &poblado, &["target"]);
    }
}

// ---------------------------------------------------------------------------
// Tests: api contable compartida (changes/batch/read, ola 2)
// ---------------------------------------------------------------------------

/// Api contable para los tests offline de las tres herramientas (ola 2):
/// delega en una `GuardedApi<FakeServer>` (G1–G5 activos, como en
/// producción) y REGISTRA cada lectura/escritura que el core hace — la
/// medida de "comandos" del cable (`servergrouplist`, `permlist`,
/// `servergroupaddperm`, …; cada método de la api mapea 1 comando).
///
/// Vive aquí para COMPARTIRLA entre los tests de `changes.rs`, `batch.rs`
/// y `read.rs` vía `crate::tools::changes::counting`. `bot-edicion` NO
/// depende de `async-trait`, así que la impl escribe los futuros boxed A
/// MANO con el desugar EXACTO de `#[async_trait::async_trait]` (aridad de
/// lifetimes y bounds espejo del trait; verificado en compilación: E0195
/// exige la aridad exacta). Los métodos que los caminos probados no usan
/// responden `Unsupported`: si el core los llamara, el test salta.
#[cfg(test)]
pub(crate) mod counting {
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::pin::Pin;

    use bed_core::api::{ApiError, PermOverviewRow, ServerApi, ServerInfo, TokenEntry};
    use bed_core::fake::FakeServer;
    use bed_core::guards::GuardedApi;
    use bed_core::model::{
        Channel, ChannelProps, ClientRef, Group, GroupKind, LivePermission, PermEntry, PermTarget,
    };
    use bed_core::snapshot::{ChannelGroupAssignment, SnapshotSource};

    /// Api contable. La api envuelta queda accesible vía [`Self::api_interna`]
    /// para siembras y para construir la `CatalogView` SIN contaminar el
    /// conteo.
    pub(crate) struct CountingApi {
        inner: GuardedApi<FakeServer>,
        llamadas: std::sync::Mutex<Vec<&'static str>>,
    }

    impl CountingApi {
        pub(crate) fn new(inner: GuardedApi<FakeServer>) -> Self {
            Self {
                inner,
                llamadas: std::sync::Mutex::new(Vec::new()),
            }
        }

        /// La api envuelta (para sembrar estado o construir la vista de
        /// catálogo sin contar sus comandos).
        pub(crate) fn api_interna(&self) -> &GuardedApi<FakeServer> {
            &self.inner
        }

        fn registra(&self, cmd: &'static str) {
            self.llamadas.lock().unwrap().push(cmd);
        }

        /// Nº de llamadas registradas de UN comando.
        pub(crate) fn n(&self, cmd: &str) -> usize {
            self.llamadas
                .lock()
                .unwrap()
                .iter()
                .filter(|c| **c == cmd)
                .count()
        }

        /// Total de comandos registrados.
        pub(crate) fn total(&self) -> usize {
            self.llamadas.lock().unwrap().len()
        }

        /// Registro completo (mensaje de un assert fallido).
        pub(crate) fn nombres(&self) -> Vec<&'static str> {
            self.llamadas.lock().unwrap().clone()
        }
    }

    /// Stub de un método del trait con el desugar EXACTO de
    /// `#[async_trait]`: los parámetros de lifetime van EN EL MISMO ORDEN
    /// de roles que el trait (self `'a`, luego los de los argumentos
    /// prestados `$lt`, y el del futuro boxed `'o` AL FINAL — el
    /// emparejamiento de firmas es POSICIONAL) y con sus bounds espejo.
    /// Responde `Unsupported` SIEMPRE — si el core llama algo del camino no
    /// probado, el test falla ruidoso.
    macro_rules! stub_unsupported {
        ($($name:ident <'a $(, $lt:lifetime)* -> 'o> ($($arg:tt)*) -> $ret:ty),* $(,)?) => {
            $(
                fn $name<'a $(, $lt)*, 'o>(
                    &'a self,
                    $($arg)*
                ) -> Pin<Box<dyn Future<Output = $ret> + Send + 'o>>
                where
                    'a: 'o,
                    Self: Sync + 'o $(, $lt: 'o)*,
                {
                    Box::pin(async move {
                        Err(ApiError::Unsupported(format!(
                            "CountingApi no implementa {} (el test fallaria si el core lo llamara)",
                            stringify!($name)
                        )))
                    })
                }
            )*
        };
    }

    impl ServerApi for CountingApi {
        fn server_groups<'a, 'o>(
            &'a self,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<Group>, ApiError>> + Send + 'o>>
        where
            'a: 'o,
            Self: Sync + 'o,
        {
            self.registra("servergrouplist");
            Box::pin(self.inner.server_groups())
        }

        fn channel_groups<'a, 'o>(
            &'a self,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<Group>, ApiError>> + Send + 'o>>
        where
            'a: 'o,
            Self: Sync + 'o,
        {
            self.registra("channelgrouplist");
            Box::pin(self.inner.channel_groups())
        }

        fn permissions<'a, 'b, 'o>(
            &'a self,
            target: &'b PermTarget,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<PermEntry>, ApiError>> + Send + 'o>>
        where
            'a: 'o,
            'b: 'o,
            Self: Sync + 'o,
        {
            self.registra("permlist");
            Box::pin(self.inner.permissions(target))
        }

        fn set_permissions<'a, 'b, 'd, 'o>(
            &'a self,
            target: &'b PermTarget,
            perms: &'d [PermEntry],
        ) -> Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'o>>
        where
            'a: 'o,
            'b: 'o,
            'd: 'o,
            Self: Sync + 'o,
        {
            self.registra("servergroupaddperm");
            Box::pin(self.inner.set_permissions(target, perms))
        }

        stub_unsupported! {
            channels<'a -> 'o>() -> Result<Vec<Channel>, ApiError>,
            clients<'a -> 'o>() -> Result<Vec<ClientRef>, ApiError>,
            client_db_find<'a, 'b -> 'o>(_query: &'b str, _by_uid: bool) -> Result<Vec<ClientRef>, ApiError>,
            client_db_info<'a -> 'o>(_cldbid: u32) -> Result<Option<ClientRef>, ApiError>,
            client_db_delete<'a -> 'o>(_cldbid: u32) -> Result<(), ApiError>,
            permission_list<'a -> 'o>() -> Result<Vec<LivePermission>, ApiError>,
            perm_overview<'a, 'b -> 'o>(_cldbid: u32, _cid: u32, _perm_name: &'b str) -> Result<Vec<PermOverviewRow>, ApiError>,
            tokens<'a -> 'o>() -> Result<Vec<TokenEntry>, ApiError>,
            server_info<'a -> 'o>() -> Result<ServerInfo, ApiError>,
            create_channel<'a, 'b, 'd -> 'o>(_name: &'b str, _parent: Option<u32>, _props: &'d ChannelProps) -> Result<u32, ApiError>,
            edit_channel<'a, 'b -> 'o>(_cid: u32, _props: &'b ChannelProps) -> Result<(), ApiError>,
            move_channel<'a -> 'o>(_cid: u32, _parent: Option<u32>, _order: Option<u64>) -> Result<(), ApiError>,
            delete_channel<'a -> 'o>(_cid: u32, _force: bool) -> Result<(), ApiError>,
            create_group<'a, 'b -> 'o>(_kind: GroupKind, _name: &'b str, _type_: Option<u32>) -> Result<u32, ApiError>,
            rename_group<'a, 'b -> 'o>(_kind: GroupKind, _id: u32, _name: &'b str) -> Result<(), ApiError>,
            copy_group<'a, 'b -> 'o>(_kind: GroupKind, _src: u32, _new_name: &'b str, _type_: Option<u32>) -> Result<u32, ApiError>,
            delete_group<'a -> 'o>(_kind: GroupKind, _id: u32, _force: bool) -> Result<(), ApiError>,
            set_server_group_member<'a -> 'o>(_sgid: u32, _cldbid: u32, _member: bool) -> Result<(), ApiError>,
            set_channel_group_of_client<'a -> 'o>(_cgid: u32, _cid: u32, _cldbid: u32) -> Result<(), ApiError>,
            remove_permissions<'a, 'b, 'd -> 'o>(_target: &'b PermTarget, _names: &'d [String]) -> Result<(), ApiError>,
            token_create<'a, 'b -> 'o>(_kind: GroupKind, _group_id: u32, _description: &'b str) -> Result<String, ApiError>,
            token_delete<'a, 'b -> 'o>(_token: &'b str) -> Result<(), ApiError>,
            server_edit<'a, 'b -> 'o>(_props: &'b BTreeMap<String, String>) -> Result<(), ApiError>
        }
    }

    impl SnapshotSource for CountingApi {
        fn group_members<'a, 'o>(
            &'a self,
            sgid: u32,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<ClientRef>, ApiError>> + Send + 'o>>
        where
            'a: 'o,
            Self: Sync + 'o,
        {
            self.registra("servergroupclientlist");
            Box::pin(self.inner.group_members(sgid))
        }

        fn channel_group_assignments<'a, 'o>(
            &'a self,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<ChannelGroupAssignment>, ApiError>> + Send + 'o>>
        where
            'a: 'o,
            Self: Sync + 'o,
        {
            self.registra("channelgroupclientlist");
            Box::pin(self.inner.channel_group_assignments())
        }
    }
}
