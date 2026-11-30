//! Planner (tarea 3.3 del plan, decisión D21): convierte un [`SnapshotDiff`]
//! («qué cambió», tarea 3.2) en un [`ChangePlan`] ORDENADO, clasificado
//! (`safe`/`destructive`) y con los guards estáticos G1–G5 ya aplicados. El
//! executor (3.4) recorre [`ChangePlan::steps`] en orden y traduce cada
//! [`PlanOp`] a SU única llamada de [`crate::api::ServerApi`], siempre a
//! través de [`crate::guards::GuardedApi`]: los guards VIVOS siguen siendo la
//! enforcement real; aquí sólo hay RECHAZO TEMPRANO ([`PlanError::Blocked`])
//! para no construir planes condenados antes de tocar el servidor.
//!
//! # Orden del plan (el núcleo de la tarea)
//!
//! 1. crear grupos (servidor, luego canal).
//! 2. permisos de grupo (set/remove; los grupos NUEVOS llevan su set completo
//!    aquí, porque `create_group` no acepta permisos).
//! 3. crear canales PADRES PRIMERO (topológico por ruta; ciclo →
//!    [`PlanError::Cycle`]; padre ausente → warning) y después los
//!    `ChannelMoved` (el move puede necesitar un canal recién creado).
//! 4. props/orden de canales existentes, permisos de canal (sets), permisos
//!    cliente-en-canal (sets) y permisos directos de cliente (sets).
//! 5. altas de miembros de grupos de servidor y de asignaciones de grupo de
//!    canal.
//! 6. ajustes del servidor (`server_edit`).
//! 7. BORRADOS AL FINAL: permisos cliente-en-canal → permisos de cliente →
//!    miembros (bajas) → permisos de canal → canales (HIJOS PRIMERO) →
//!    grupos. Quitar miembros de un grupo va ANTES de borrar el grupo, que
//!    sale con `force = false`.
//!
//! Rationale: cada paso sólo puede referenciar entidades creadas ANTES
//! (asignaciones a canales nuevos, permisos a grupos nuevos) y los borrados
//! no pueden romper pasos previos (borrar un padre arrastraría hijos que el
//! plan aún no movió).
//!
//! # Renames y movimientos (limitación v1, documentada)
//!
//! El differ empareja canales por RUTA completa: un movimiento (mismo nombre
//! hoja, props/permisos idénticos) llega como UN [`Change::ChannelMoved`] →
//! UN paso [`PlanOp::MoveChannel`]. Un RENOMBRE llega como remove+add; el
//! planner lo detecta por HEURÍSTICA (removed+added con el MISMO
//! `parent_path`) SÓLO para avisar en [`ChangePlan::warnings`] — los pasos
//! son delete+create igualmente (los hijos de un renombrado también se
//! borran y recrean).
//!
//! # Guards estáticos (misma semántica que `guards.rs`, a nivel de plan)
//!
//! - **G1**: ningún [`PlanOp::DeleteChannel`] cuyo path sea el del canal por
//!   defecto o un ANCESTRO suyo (resuelto desde `current` con
//!   `diff::channel_path`). Editar/mover NO se chequea (G1 lo permite).
//! - **G2**: pasos que tocan por NOMBRE un grupo de `protected_server_groups`
//!   (ids resueltos a nombres vía `current`) y `SetServerSetting` de las
//!   claves de grupo por defecto apuntando a un id protegido (comparación
//!   numérica, igual que el guard vivo).
//! - **G3**: permisos de cliente/cliente-en-canal del EDITOR; quitar al
//!   EDITOR de sus grupos; BORRAR uno de sus grupos (lo expulsa y destruye
//!   sus críticos); bajar/quitar/NEGAR críticos (`CriticalPerms::embedded`)
//!   en grupos del EDITOR (el valor VIEJO se lee de `current`, como el
//!   guard vivo lee del servidor); nivel de seguridad exigido por encima
//!   del nuestro.
//! - **G5** (`test_mode`): nombres de entidad sin el prefijo → bloqueado;
//!   `SetServerSetting` SIEMPRE bloqueado.
//!
//! # Hash y huella (3.5 se vincula a ellos)
//!
//! - [`ChangePlan::plan_hash`]: SHA-256 hex de la serialización JSON
//!   canónica de los PASOS (`serde_json` es determinista: orden de campos
//!   fijo y `steps` ordenado). NO incluye `created_at` ni `plan_id`: dos
//!   planes con los mismos pasos comparten hash. `plan_id` = primeros 8
//!   caracteres hex del hash.
//! - [`ChangePlan::state_fingerprint`]: SHA-256 hex de una PROYECCIÓN
//!   canónica de `current` (canales/grupos/asignaciones/perms ORDENADOS,
//!   entradas de permiso COMPLETAS — no sólo conteos: un cambio de VALOR
//!   debe mover la huella). 3.4/3.5 la revalidan antes de aplicar.
//!
//! # Contrato con el executor (3.4)
//!
//! - Rutas de canal (`path`/`parent_path`) se resuelven contra `current`
//!   (con `diff::channel_path`) MÁS los cid devueltos por los creates del
//!   propio plan; nombres de grupo contra `current` MÁS los ids devueltos
//!   por los creates de grupo. `cldbid` va directo (estable).
//! - [`PlanOp::EditChannel`] sólo lleva los campos cambiados; limpiar un
//!   campo (`Some → None`) NO es expresable en v1 → warning.
//! - [`PlanOp::MoveChannel`] con `new_parent_path: None` es un movimiento a
//!   RAÍZ o un REORDENAMIENTO (`order: Some`) en el mismo padre: el
//!   executor usa el padre actual cuando el path del propio op ya está en
//!   raíz (semántica unificada: el padre SIEMPRE se deriva de
//!   `parent_of(path)` si `new_parent_path` es `None`).
//! - No hay operación de «desasignar» grupo de canal: las bajas de
//!   `assignments` quedan en warnings (limitación v1).
//! - `force` de [`PlanOp::DeleteChannel`]: `true` sólo si el canal tiene
//!   hijos EN `current` (los ocupantes no son observables en el snapshot;
//!   el servidor responderá su error real y el executor para con reporte).
//! - [`PlanOp::RenameGroup`] y [`PlanOp::CopyGroup`] nunca salen de
//!   `plan_from_diff` (el differ empareja grupos por nombre); existen para
//!   la ruta de restore/plantillas (3.4/3.7) y SÍ pasan los guards
//!   estáticos si alguien los planifica.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::catalog::Catalog;
use crate::diff::{
    AssignmentChange, Change, EntityDiff, SettingChange, SnapshotDiff, channel_path,
};
use crate::guards::{CriticalPerms, DEFAULT_GROUP_KEYS, GuardConfig};
use crate::model::{ChannelProps, GroupKind, PermEntry};
use crate::snapshot::Snapshot;

// ---- Claves de `serveredit` ----

// Las claves que fijan el grupo POR DEFECTO (G2) vienen de guards.rs:
// `crate::guards::DEFAULT_GROUP_KEYS` es la FUENTE DE VERDAD compartida
// (6 grafías: TeaSpeak + TS3 para servidor, canal y admin de canal). Antes
// este módulo llevaba una copia privada de 4 grafías que podía
// desincronizarse; hoy ambas capas usan la MISMA const.

/// Clave del nivel de seguridad exigido (G3d).
const SECURITY_LEVEL_KEY: &str = "virtualserver_needed_identity_security_level";

// ---------------------------------------------------------------- tipos ----

/// Un paso ejecutable: una llamada de [`crate::api::ServerApi`] vía
/// [`crate::guards::GuardedApi`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    /// Orden de ejecución (0..n consecutivo).
    pub id: usize,
    /// La operación a ejecutar.
    pub op: PlanOp,
    /// Clave humana para mostrar (ruta, `server group 'X'`, …).
    pub entity: String,
    /// Clasificación (borrar/quitar permisos/miembros o tocar ajustes de
    /// servidor = destructive).
    pub destructive: bool,
}

/// Operación del plan. Cada variante documenta LA llamada de
/// [`crate::api::ServerApi`] a la que la traduce el executor (3.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlanOp {
    /// → [`crate::api::ServerApi::create_channel`] (`channelcreate`). El cid
    /// devuelto se registra para resolver `path` en pasos posteriores.
    CreateChannel {
        path: String,
        parent_path: Option<String>,
        name: String,
        props: ChannelProps,
    },
    /// → [`crate::api::ServerApi::edit_channel`] (`channeledit`). Sólo lleva
    /// los campos CAMBIADOS (los `Some` se envían; limpiar no es expresable
    /// en v1).
    EditChannel { path: String, props: ChannelProps },
    /// → [`crate::api::ServerApi::move_channel`] (`channelmove`).
    /// `new_parent_path: Some(p)` reparenta (None ⇒ raíz);
    /// `new_parent_path: None` + `order: Some(_)` = reordenar en el MISMO
    /// padre (el executor usa el padre actual).
    MoveChannel {
        path: String,
        new_parent_path: Option<String>,
        order: Option<u64>,
    },
    /// → [`crate::api::ServerApi::delete_channel`] (`channeldelete`).
    /// `force = true` sólo si tenía hijos en `current` (G1 ya validó).
    DeleteChannel { path: String, force: bool },
    /// → [`crate::api::ServerApi::set_permissions`] sobre
    /// [`crate::model::PermTarget::Channel`] (`channeladdperm` en lote).
    SetChannelPerms { path: String, perms: Vec<PermEntry> },
    /// → [`crate::api::ServerApi::remove_permissions`] sobre `Channel`
    /// (`channeldelperm` en lote).
    RemoveChannelPerms { path: String, names: Vec<String> },
    /// → [`crate::api::ServerApi::create_group`] (`servergroupadd` /
    /// `channelgroupadd`); el id devuelto se registra para el nombre.
    CreateGroup {
        kind: GroupKind,
        name: String,
        type_: Option<u32>,
    },
    /// → [`crate::api::ServerApi::rename_group`] (`servergrouprename` /
    /// `channelgrouprename`). Ruta de plantillas/restore: el diff nunca la
    /// genera (empareja grupos por nombre).
    RenameGroup {
        kind: GroupKind,
        name: String,
        new_name: String,
    },
    /// → [`crate::api::ServerApi::delete_group`] (`servergroupdel` /
    /// `channelgroupdel`); el planner siempre sale con `force = false`
    /// (los miembros se quitan en pasos previos).
    DeleteGroup {
        kind: GroupKind,
        name: String,
        force: bool,
    },
    /// → [`crate::api::ServerApi::copy_group`] (`servergroupcopy` /
    /// `channelgroupcopy`). Ruta de RESTORE/plantillas (3.4/3.7):
    /// `plan_from_diff` nunca la genera (G2 protege el origen).
    CopyGroup {
        kind: GroupKind,
        from: String,
        new_name: String,
        type_: Option<u32>,
    },
    /// → [`crate::api::ServerApi::set_permissions`] sobre
    /// `ServerGroup`/`ChannelGroup` (sólo entradas CAMBIADAS/AÑADIDAS).
    SetGroupPerms {
        kind: GroupKind,
        name: String,
        perms: Vec<PermEntry>,
    },
    /// → [`crate::api::ServerApi::remove_permissions`] sobre el grupo (sólo
    /// nombres ELIMINADOS del diff).
    RemoveGroupPerms {
        kind: GroupKind,
        name: String,
        names: Vec<String>,
    },
    /// → [`crate::api::ServerApi::set_server_group_member`] (addclient).
    AddGroupMember {
        sgid_name: String,
        cldbid: u32,
        nickname: String,
    },
    /// → [`crate::api::ServerApi::set_server_group_member`] (delclient).
    /// Destructive (perder el grupo pierde permisos).
    RemoveGroupMember {
        sgid_name: String,
        cldbid: u32,
        nickname: String,
    },
    /// → [`crate::api::ServerApi::set_channel_group_of_client`]
    /// (`setclientchannelgroup`).
    AssignChannelGroup {
        path: String,
        cgid_name: String,
        cldbid: u32,
    },
    /// → [`crate::api::ServerApi::set_permissions`] sobre
    /// [`crate::model::PermTarget::Client`] (`clientaddperm` en lote).
    SetClientPerms { cldbid: u32, perms: Vec<PermEntry> },
    /// → [`crate::api::ServerApi::remove_permissions`] sobre `Client`.
    RemoveClientPerms { cldbid: u32, names: Vec<String> },
    /// → [`crate::api::ServerApi::set_permissions`] sobre
    /// `ChannelClient` (`channelclientaddperm` en lote).
    SetChannelClientPerms {
        path: String,
        cldbid: u32,
        perms: Vec<PermEntry>,
    },
    /// → [`crate::api::ServerApi::remove_permissions`] sobre `ChannelClient`.
    RemoveChannelClientPerms {
        path: String,
        cldbid: u32,
        names: Vec<String>,
    },
    /// → [`crate::api::ServerApi::server_edit`] (`serveredit key=value`).
    /// SIEMPRE destructive (ajustes de nivel servidor).
    SetServerSetting { key: String, value: String },
    // NOTE: las asignaciones/permisos que referencian canales creados por el
    // propio plan quedan ordenados DESPUÉS de esos creates (fases 4/5 tras
    // la fase 3): dependencia resuelta por el ORDEN, no por ids.
}

/// Error al CONSTRUIR un plan (rechazo temprano; la enforcement real sigue
/// siendo el [`crate::guards::GuardedApi`] vivo del executor).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    /// El conjunto de canales a crear tiene un ciclo de padres (sólo
    /// posible con diffs inconsistentes: `diff()` deriva `parent_path` de
    /// la propia ruta, que siempre encoge; el check es defensivo para
    /// cualquier productor futuro de diffs).
    #[error("cycle in the channel tree to create: {0}")]
    Cycle(String),
    /// Guard estático G1–G5 opuesto a un paso del plan.
    #[error("plan blocked by guard {rule}: {reason}")]
    Blocked { rule: String, reason: String },
}

/// Plan de cambios completo: lo que el executor (3.4) ejecuta y 3.5 vincula
/// a un token de confirmación (`plan_hash` + huella de estado).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangePlan {
    /// Id corto (primeros 8 hex de [`ChangePlan::plan_hash`]).
    pub plan_id: String,
    /// SHA-256 hex de la serialización canónica de los pasos (sin
    /// `created_at` ni `plan_id`); 3.5 lo mete en el HMAC del token.
    pub plan_hash: String,
    /// Segundos Unix de la creación (parámetro; los tests lo fijan).
    pub created_at: u64,
    /// Pasos en ORDEN de ejecución, ids 0..n consecutivos.
    pub steps: Vec<PlanStep>,
    /// Avisos no bloqueantes (renames como delete+create, campos no
    /// expresables, bajas de asignaciones…).
    pub warnings: Vec<String>,
}

impl ChangePlan {
    /// Resumen EN de una línea: `plan <id>: N steps (S safe, D destructive);
    /// create_channel=2; …; warnings=1`.
    pub fn summary(&self) -> String {
        let safe = self.steps.iter().filter(|s| !s.destructive).count();
        let destructive = self.steps.len() - safe;
        let mut parts = vec![format!(
            "plan {}: {} steps ({safe} safe, {destructive} destructive)",
            self.plan_id,
            self.steps.len()
        )];
        let mut counts: Vec<(&'static str, usize)> = Vec::new();
        for step in &self.steps {
            let name = op_name(&step.op);
            match counts.iter_mut().find(|(k, _)| *k == name) {
                Some((_, c)) => *c += 1,
                None => counts.push((name, 1)),
            }
        }
        for (name, count) in counts {
            parts.push(format!("{name}={count}"));
        }
        if !self.warnings.is_empty() {
            parts.push(format!("warnings={}", self.warnings.len()));
        }
        parts.join("; ")
    }

    /// Volcado legible EN: una línea por paso (`#id [safe|destructive] op
    /// entity`) más los warnings. Para el dry-run de las tools (5.3/5.4).
    pub fn render(&self) -> String {
        let mut out = String::new();
        for step in &self.steps {
            let flag = if step.destructive {
                "[destructive]"
            } else {
                "[safe]"
            };
            let _ = writeln!(
                out,
                "#{} {flag} {} {}",
                step.id,
                op_name(&step.op),
                step.entity
            );
        }
        for w in &self.warnings {
            let _ = writeln!(out, "warning: {w}");
        }
        out
    }

    /// Huella CANÓNICA del estado (`current`): SHA-256 hex de una proyección
    /// ordenada (canales por cid, grupos por id, asignaciones, perms por
    /// nombre con valor/negated/skip completos). 3.4/3.5 la comparan antes
    /// de aplicar: si cambió, el estado ya no es el que el plan asumía.
    pub fn state_fingerprint(current: &Snapshot) -> String {
        sha256_hex(
            &serde_json::to_vec(&fingerprint_projection(current))
                .expect("fingerprint projection always serializes"),
        )
    }
}

/// `plan_from_diff` con `created_at` del reloj real. Para planes
/// deterministas en tests usa [`plan_from_diff_at`].
pub fn plan_from_diff(
    diff: &SnapshotDiff,
    current: &Snapshot,
    guard: &GuardConfig,
) -> Result<ChangePlan, PlanError> {
    plan_from_diff_at(diff, current, guard, unix_now())
}

/// Construye el plan que transforma `current` en el estado deseado del que
/// `diff` es el delta (`diff = diff(current, deseado)`; altas = crear,
/// bajas = borrar). `created_at` va por parámetro para tests/reproducibilidad.
///
/// Falla con [`PlanError::Blocked`] si CUALQUIER paso choca con un guard
/// estático (rechazo temprano del plan entero) o con [`PlanError::Cycle`]
/// si los canales a crear forman un ciclo de padres.
pub fn plan_from_diff_at(
    diff: &SnapshotDiff,
    current: &Snapshot,
    guard: &GuardConfig,
    created_at: u64,
) -> Result<ChangePlan, PlanError> {
    let mut warnings: Vec<String> = Vec::new();
    let mut raw: Vec<RawStep> = Vec::new();

    // Warnings de renames (análisis; los pasos delete+create salen solos).
    warnings.extend(rename_warnings(&diff.channels));

    // Fase 1: crear grupos (servidor → canal).
    raw.extend(group_create_steps(&diff.server_groups, GroupKind::Server));
    raw.extend(group_create_steps(&diff.channel_groups, GroupKind::Channel));
    // Fase 2: permisos de grupo (incluye el set completo de los NUEVOS).
    raw.extend(group_perm_steps(&diff.server_groups, GroupKind::Server));
    raw.extend(group_perm_steps(&diff.channel_groups, GroupKind::Channel));
    // Fase 3: canales, padres primero (topológico por ruta) + movimientos.
    let (creates, mut create_warnings) = channel_create_steps(&diff.channels, current)?;
    warnings.append(&mut create_warnings);
    raw.extend(creates);
    raw.extend(channel_moved_steps(&diff.channels));
    // Fase 4: props de canales existentes + permisos de canal + cliente.
    raw.extend(channel_edit_steps(&diff.channels, &mut warnings));
    raw.extend(channel_added_perm_steps(&diff.channels));
    raw.extend(channel_client_perm_steps(&diff.channel_client_perms));
    raw.extend(client_perm_steps(&diff.client_perms));
    // Fase 5: altas de miembros y asignaciones de grupo de canal.
    raw.extend(member_steps(&diff.server_groups, true));
    raw.extend(assignment_add_steps(&diff.assignments.added, &mut warnings));
    // Fase 6: ajustes del servidor.
    raw.extend(server_setting_steps(&diff.server, &mut warnings));
    // Fase 7: BORRADOS AL FINAL.
    raw.extend(channel_client_perm_remove_steps(&diff.channel_client_perms));
    raw.extend(client_perm_remove_steps(&diff.client_perms));
    raw.extend(member_steps(&diff.server_groups, false));
    assignment_remove_warnings(&diff.assignments.removed, &mut warnings);
    raw.extend(channel_perm_remove_steps(&diff.channels));
    raw.extend(channel_delete_steps(&diff.channels, current, &mut warnings));
    raw.extend(group_delete_steps(&diff.server_groups, GroupKind::Server));
    raw.extend(group_delete_steps(&diff.channel_groups, GroupKind::Channel));

    // Guards estáticos: cualquier paso bloqueado FALLA el plan entero.
    for step in &raw {
        check_step(step, current, guard)?;
    }

    let steps: Vec<PlanStep> = raw
        .into_iter()
        .enumerate()
        .map(|(id, r)| PlanStep {
            id,
            op: r.op,
            entity: r.entity,
            destructive: r.destructive,
        })
        .collect();
    // Hash canónico: sólo los pasos (ids+ops+entities+flag determinista del
    // op); created_at y plan_id NO participan.
    let plan_hash = sha256_hex(&serde_json::to_vec(&steps).expect("PlanStep always serializes"));
    Ok(ChangePlan {
        plan_id: plan_hash[..8].to_owned(),
        plan_hash,
        created_at,
        steps,
        warnings,
    })
}

// ------------------------------------------------------- paso interno ----

/// Paso antes de numerar. `g5_names` lleva los NOMBRES de entidad que G5
/// debe validar en modo test (nombre hoja de canal, nombre de grupo,
/// nickname); los ops sin nombre visible (p. ej. permisos de cliente de un
/// `Changed` con sólo `cldbid`) lo dejan vacío y los valida el guard VIVO.
struct RawStep {
    op: PlanOp,
    entity: String,
    destructive: bool,
    g5_names: Vec<(&'static str, String)>,
}

impl RawStep {
    fn new(op: PlanOp, entity: String, g5_names: Vec<(&'static str, String)>) -> Self {
        let destructive = destructive(&op);
        Self {
            op,
            entity,
            destructive,
            g5_names,
        }
    }
}

/// Clasificación destructive: borrar entidades, quitar permisos, quitar
/// miembros y tocar ajustes de servidor. El resto es safe.
fn destructive(op: &PlanOp) -> bool {
    matches!(
        op,
        PlanOp::DeleteChannel { .. }
            | PlanOp::DeleteGroup { .. }
            | PlanOp::RemoveChannelPerms { .. }
            | PlanOp::RemoveGroupPerms { .. }
            | PlanOp::RemoveClientPerms { .. }
            | PlanOp::RemoveChannelClientPerms { .. }
            | PlanOp::RemoveGroupMember { .. }
            | PlanOp::SetServerSetting { .. }
    )
}

/// Nombre corto del op (summary/render).
fn op_name(op: &PlanOp) -> &'static str {
    match op {
        PlanOp::CreateChannel { .. } => "create_channel",
        PlanOp::EditChannel { .. } => "edit_channel",
        PlanOp::MoveChannel { .. } => "move_channel",
        PlanOp::DeleteChannel { .. } => "delete_channel",
        PlanOp::SetChannelPerms { .. } => "set_channel_perms",
        PlanOp::RemoveChannelPerms { .. } => "remove_channel_perms",
        PlanOp::CreateGroup { .. } => "create_group",
        PlanOp::RenameGroup { .. } => "rename_group",
        PlanOp::DeleteGroup { .. } => "delete_group",
        PlanOp::CopyGroup { .. } => "copy_group",
        PlanOp::SetGroupPerms { .. } => "set_group_perms",
        PlanOp::RemoveGroupPerms { .. } => "remove_group_perms",
        PlanOp::AddGroupMember { .. } => "add_group_member",
        PlanOp::RemoveGroupMember { .. } => "remove_group_member",
        PlanOp::AssignChannelGroup { .. } => "assign_channel_group",
        PlanOp::SetClientPerms { .. } => "set_client_perms",
        PlanOp::RemoveClientPerms { .. } => "remove_client_perms",
        PlanOp::SetChannelClientPerms { .. } => "set_channel_client_perms",
        PlanOp::RemoveChannelClientPerms { .. } => "remove_channel_client_perms",
        PlanOp::SetServerSetting { .. } => "set_server_setting",
    }
}

// --------------------------------------------------------- helpers ------

/// Último segmento de una ruta (nombre hoja).
fn leaf_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Ruta del padre (`None` para raíz).
fn parent_of(path: &str) -> Option<String> {
    path.rsplit_once('/').map(|(parent, _)| parent.to_owned())
}

/// ¿Es `ancestor` un ancestro por COMPONENTES de `descendant`?
/// (`"A"` es ancestro de `"A/B"` pero NO de `"AB"`.)
fn is_ancestor(ancestor: &str, descendant: &str) -> bool {
    descendant.len() > ancestor.len()
        && descendant.starts_with(ancestor)
        && descendant[ancestor.len()..].starts_with('/')
}

/// D6: los permisos del plan viajan por NOMBRE; el id informativo se
/// descarta en cada entrada planificada.
fn strip_ids(perms: Vec<PermEntry>) -> Vec<PermEntry> {
    perms
        .into_iter()
        .map(|mut e| {
            e.id = None;
            e
        })
        .collect()
}

/// Clave humana de un grupo: `server group 'X'` / `channel group 'X'`.
fn group_entity(kind: GroupKind, name: &str) -> String {
    format!(
        "{} group '{name}'",
        match kind {
            GroupKind::Server => "server",
            GroupKind::Channel => "channel",
        }
    )
}

/// Ruta del canal por defecto en `current` (`None` si no hay o su ruta está
/// rota).
fn default_channel_path(current: &Snapshot) -> Option<String> {
    let cid = current
        .channels
        .iter()
        .find(|c| c.props.flag_default == Some(true))?
        .cid;
    channel_path(current, cid)
}

/// id de un grupo por nombre en `current` (resolución nombre→id de G2/G3).
fn resolve_group_id(current: &Snapshot, kind: GroupKind, name: &str) -> Option<u32> {
    let groups = match kind {
        GroupKind::Server => &current.server_groups,
        GroupKind::Channel => &current.channel_groups,
    };
    groups.iter().find(|g| g.name == name).map(|g| g.id)
}

/// Nombres de los grupos protegidos, resueltos por id desde `current`.
fn protected_group_names<'a>(current: &'a Snapshot, guard: &GuardConfig) -> Vec<&'a str> {
    current
        .server_groups
        .iter()
        .filter(|g| guard.protected_server_groups.contains(&g.id))
        .map(|g| g.name.as_str())
        .collect()
}

fn blocked(rule: &str, reason: impl std::fmt::Display) -> PlanError {
    PlanError::Blocked {
        rule: rule.to_owned(),
        reason: reason.to_string(),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Reloj del planner (std::time); anterior a la época → 0.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Clave de una entidad emparejada.
fn key_of<T>(e: &EntityDiff<T>) -> &str {
    match e {
        EntityDiff::Added { key, .. }
        | EntityDiff::Removed { key, .. }
        | EntityDiff::Changed { key, .. } => key,
    }
}

// -------------------------------------------------- fases del plan ------

/// Warnings de RENAME: el differ empareja canales por ruta completa, así que
/// un renombre llega como remove+add. Emparejamos removed/added por el MISMO
/// `parent_path` (un renombre no cambia de padre) SÓLO para avisar; los
/// pasos delete+create salen igual sin el emparejamiento.
fn rename_warnings(section: &[EntityDiff<crate::diff::ChannelData>]) -> Vec<String> {
    use crate::diff::ChannelData;
    let mut by_parent: BTreeMap<Option<&str>, (Vec<&str>, Vec<&str>)> = BTreeMap::new();
    for e in section {
        match e {
            EntityDiff::Removed {
                key,
                value: ChannelData { parent_path, .. },
            } => {
                by_parent
                    .entry(parent_path.as_deref())
                    .or_default()
                    .0
                    .push(key.as_str());
            }
            EntityDiff::Added {
                key,
                value: ChannelData { parent_path, .. },
            } => {
                by_parent
                    .entry(parent_path.as_deref())
                    .or_default()
                    .1
                    .push(key.as_str());
            }
            EntityDiff::Changed { .. } => {}
        }
    }
    let mut out = Vec::new();
    for pairs in by_parent.into_values().filter_map(|(mut r, mut a)| {
        r.sort_unstable();
        a.sort_unstable();
        (!r.is_empty() && !a.is_empty()).then(|| r.into_iter().zip(a))
    }) {
        for (old, new) in pairs {
            out.push(format!(
                "channel '{old}' looks like a rename to '{new}': planned as delete+create \
                 (v1 limitation: the differ pairs channels by full path, so renames are not \
                 detected — children of a renamed channel are deleted and recreated too)"
            ));
        }
    }
    out
}

/// Fase 1: altas de grupos (`create_group`); los permisos/miembros del grupo
/// nuevo van en fases posteriores.
fn group_create_steps(
    section: &[EntityDiff<crate::diff::GroupData>],
    kind: GroupKind,
) -> Vec<RawStep> {
    section
        .iter()
        .filter_map(|e| match e {
            EntityDiff::Added { key, value } => Some(RawStep::new(
                PlanOp::CreateGroup {
                    kind,
                    name: key.clone(),
                    type_: value.type_,
                },
                group_entity(kind, key),
                vec![("group", key.clone())],
            )),
            _ => None,
        })
        .collect()
}

/// Fase 2: permisos de grupo. `Added` → set completo (create_group no lleva
/// permisos); `Changed` → sólo entradas añadidas/cambiadas (set) y
/// eliminadas (remove), desde `Change::Perm*`.
fn group_perm_steps(
    section: &[EntityDiff<crate::diff::GroupData>],
    kind: GroupKind,
) -> Vec<RawStep> {
    use crate::diff::Change;
    let mut out = Vec::new();
    for e in section {
        match e {
            EntityDiff::Added { key, value } if !value.perms.is_empty() => {
                out.push(RawStep::new(
                    PlanOp::SetGroupPerms {
                        kind,
                        name: key.clone(),
                        perms: strip_ids(value.perms.clone()),
                    },
                    group_entity(kind, key),
                    vec![("group", key.clone())],
                ));
            }
            EntityDiff::Changed { key, changes } => {
                let mut set: Vec<PermEntry> = Vec::new();
                let mut removed: Vec<String> = Vec::new();
                for c in changes {
                    match c {
                        Change::PermAdded { entry, .. } => set.push(entry.clone()),
                        Change::PermChanged { new, .. } => set.push(new.clone()),
                        Change::PermRemoved { name, .. } => removed.push(name.clone()),
                        _ => {}
                    }
                }
                if !set.is_empty() {
                    out.push(RawStep::new(
                        PlanOp::SetGroupPerms {
                            kind,
                            name: key.clone(),
                            perms: strip_ids(set),
                        },
                        group_entity(kind, key),
                        vec![("group", key.clone())],
                    ));
                }
                if !removed.is_empty() {
                    out.push(RawStep::new(
                        PlanOp::RemoveGroupPerms {
                            kind,
                            name: key.clone(),
                            names: removed,
                        },
                        group_entity(kind, key),
                        vec![("group", key.clone())],
                    ));
                }
            }
            _ => {}
        }
    }
    out
}

/// Fase 3: crear canales PADRES PRIMERO. Topológico por ruta: un alta sólo
/// se emite cuando su `parent_path` está en `current` o ya fue emitida.
/// Ciclo → [`PlanError::Cycle`]; padre ausente → warning (el paso se emite
/// igual: el executor fallará ahí con su reporte parcial).
fn channel_create_steps(
    section: &[EntityDiff<crate::diff::ChannelData>],
    current: &Snapshot,
) -> Result<(Vec<RawStep>, Vec<String>), PlanError> {
    use crate::diff::ChannelData;
    let mut pending: Vec<(String, &ChannelData)> = section
        .iter()
        .filter_map(|e| match e {
            EntityDiff::Added { key, value } => Some((key.clone(), value)),
            _ => None,
        })
        .collect();
    // Determinista: por ruta.
    pending.sort_by(|a, b| a.0.cmp(&b.0));

    let mut known: std::collections::BTreeSet<String> = current
        .channels
        .iter()
        .filter_map(|c| channel_path(current, c.cid))
        .collect();

    let mut emitted: Vec<(String, &ChannelData)> = Vec::new();
    loop {
        let mut progressed = false;
        let mut remaining = Vec::new();
        for entry in pending {
            let ready = match &entry.1.parent_path {
                None => true,
                Some(parent) => known.contains(parent),
            };
            if ready {
                known.insert(entry.0.clone());
                emitted.push(entry);
                progressed = true;
            } else {
                remaining.push(entry);
            }
        }
        pending = remaining;
        if pending.is_empty() || !progressed {
            break;
        }
    }

    let mut warnings = Vec::new();
    if !pending.is_empty() {
        // Atascados: ¿ciclo real o padre ausente? Camina la cadena de padres
        // dentro del conjunto pendiente; revisitar = ciclo.
        let pending_paths: std::collections::BTreeSet<&str> =
            pending.iter().map(|(p, _)| p.as_str()).collect();
        let mut cyclic: Vec<String> = Vec::new();
        for (path, _) in &pending {
            let mut seen: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
            let mut cur = Some(path.as_str());
            let mut is_cycle = false;
            while let Some(p) = cur {
                if !pending_paths.contains(p) {
                    break;
                }
                if !seen.insert(p) {
                    is_cycle = true;
                    break;
                }
                cur = pending
                    .iter()
                    .find(|(pp, _)| pp.as_str() == p)
                    .and_then(|(_, d)| d.parent_path.as_deref());
            }
            if is_cycle {
                cyclic.push((*path).clone());
            }
        }
        if !cyclic.is_empty() {
            cyclic.sort();
            cyclic.dedup();
            return Err(PlanError::Cycle(cyclic.join(", ")));
        }
        for (path, data) in &pending {
            warnings.push(format!(
                "channel '{path}': parent '{}' is neither in the current server nor created \
                 by this plan; the create may fail at execution",
                data.parent_path.as_deref().unwrap_or("<root>")
            ));
        }
        emitted.extend(pending.iter().cloned());
    }

    let out = emitted
        .into_iter()
        .map(|(path, data)| {
            let leaf = leaf_of(&path).to_owned();
            RawStep::new(
                PlanOp::CreateChannel {
                    parent_path: data.parent_path.clone(),
                    name: data.name.clone(),
                    props: data.props.clone(),
                    path: path.clone(),
                },
                path,
                vec![("channel", leaf)],
            )
        })
        .collect();
    Ok((out, warnings))
}

/// Fase 3 (cola): `Change::ChannelMoved` → UN `MoveChannel` (no delete+create).
fn channel_moved_steps(section: &[EntityDiff<crate::diff::ChannelData>]) -> Vec<RawStep> {
    section
        .iter()
        .filter_map(|e| match e {
            EntityDiff::Changed { changes, .. } => match changes.as_slice() {
                [Change::ChannelMoved { old_path, new_path }] => {
                    let leaf = leaf_of(new_path).to_owned();
                    Some(RawStep::new(
                        PlanOp::MoveChannel {
                            path: new_path.clone(),
                            new_parent_path: parent_of(new_path),
                            order: None,
                        },
                        format!("channel '{old_path}' -> '{new_path}'"),
                        vec![("channel", leaf)],
                    ))
                }
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Fase 4: canales `Changed` (no movidos): props cambiadas → `EditChannel`
/// (sólo campos con valor nuevo), `order` → `MoveChannel` (reordenar en el
/// mismo padre) y permisos añadidos/cambiados → `SetChannelPerms`.
fn channel_edit_steps(
    section: &[EntityDiff<crate::diff::ChannelData>],
    warnings: &mut Vec<String>,
) -> Vec<RawStep> {
    use crate::diff::{Change, PropValue};
    let mut out = Vec::new();
    for e in section {
        let EntityDiff::Changed { key, changes } = e else {
            continue;
        };
        // Los movidos sólo traen ChannelMoved (un solo cambio).
        if matches!(changes.as_slice(), [Change::ChannelMoved { .. }]) {
            continue;
        }
        let mut props = ChannelProps::default();
        let mut has_props = false;
        let mut order_changed = false;
        let mut new_order: Option<u64> = None;
        let mut perm_set: Vec<PermEntry> = Vec::new();
        for c in changes {
            match c {
                Change::PropsChanged { field, new, .. } => match field.as_str() {
                    "order" => {
                        order_changed = true;
                        new_order = new.as_ref().and_then(|v| match v {
                            PropValue::Int(i) => Some((*i).max(0) as u64),
                            _ => None,
                        });
                    }
                    "password_set" => warnings.push(format!(
                        "channel '{key}': password_set changed but passwords cannot be read \
                         or restored (snapshot rule); skipped"
                    )),
                    "flag_default" => warnings.push(format!(
                        "channel '{key}': flag_default is one-way (G1) and cannot be \
                         planned; skipped"
                    )),
                    _ => match new {
                        Some(v) => {
                            if apply_prop(&mut props, field, v) {
                                has_props = true;
                            }
                        }
                        None => warnings.push(format!(
                            "channel '{key}': clearing '{field}' is not expressible in v1 \
                             (only set fields are sent); skipped"
                        )),
                    },
                },
                Change::PermAdded { entry, .. } => perm_set.push(entry.clone()),
                Change::PermChanged { new, .. } => perm_set.push(new.clone()),
                _ => {}
            }
        }
        let leaf = leaf_of(key).to_owned();
        if has_props {
            out.push(RawStep::new(
                PlanOp::EditChannel {
                    path: key.clone(),
                    props: props.clone(),
                },
                format!("channel '{key}'"),
                vec![("channel", leaf.clone())],
            ));
        }
        if order_changed {
            out.push(RawStep::new(
                PlanOp::MoveChannel {
                    path: key.clone(),
                    new_parent_path: None,
                    order: new_order,
                },
                format!("channel '{key}' (order)"),
                vec![("channel", leaf.clone())],
            ));
        }
        if !perm_set.is_empty() {
            out.push(RawStep::new(
                PlanOp::SetChannelPerms {
                    path: key.clone(),
                    perms: strip_ids(perm_set),
                },
                format!("channel '{key}'"),
                vec![("channel", leaf)],
            ));
        }
    }
    out
}

/// Aplica un [`crate::diff::PropValue`] nuevo al campo `field` de
/// [`ChannelProps`]. `false` = campo desconocido/tipo inesperado (se
/// ignora; el diff sólo emite campos conocidos hoy).
fn apply_prop(props: &mut ChannelProps, field: &str, value: &crate::diff::PropValue) -> bool {
    use crate::diff::PropValue;
    match (field, value) {
        ("topic", PropValue::Str(s)) => props.topic = Some(s.clone()),
        ("description", PropValue::Str(s)) => props.description = Some(s.clone()),
        ("codec", PropValue::Str(s)) => props.codec = Some(s.clone()),
        ("flag_permanent", PropValue::Bool(b)) => props.flag_permanent = Some(*b),
        ("flag_semi_permanent", PropValue::Bool(b)) => props.flag_semi_permanent = Some(*b),
        ("codec_quality", PropValue::Int(i)) => props.codec_quality = Some(*i),
        ("max_clients", PropValue::Int(i)) => props.max_clients = Some(*i),
        ("max_family_clients", PropValue::Int(i)) => props.max_family_clients = Some(*i),
        ("needed_talk_power", PropValue::Int(i)) => props.needed_talk_power = Some(*i),
        _ => return false,
    }
    true
}

/// Fase 4: permisos COMPLETOS de los canales NUEVOS (create_channel no lleva
/// permisos; el executor los aplica tras crear).
fn channel_added_perm_steps(section: &[EntityDiff<crate::diff::ChannelData>]) -> Vec<RawStep> {
    section
        .iter()
        .filter_map(|e| match e {
            EntityDiff::Added { key, value } if !value.perms.is_empty() => {
                let leaf = leaf_of(key).to_owned();
                Some(RawStep::new(
                    PlanOp::SetChannelPerms {
                        path: key.clone(),
                        perms: strip_ids(value.perms.clone()),
                    },
                    format!("channel '{key}'"),
                    vec![("channel", leaf)],
                ))
            }
            _ => None,
        })
        .collect()
}

/// Fase 4: permisos cliente-en-canal (nivel 5) ALTAS y CAMBIOS.
fn channel_client_perm_steps(
    section: &[EntityDiff<crate::diff::ChannelClientPermsData>],
) -> Vec<RawStep> {
    use crate::diff::{Change, ChannelClientPermsData};
    let mut out = Vec::new();
    for e in section {
        let perms: Vec<PermEntry> = match e {
            EntityDiff::Added {
                value: ChannelClientPermsData { perms, .. },
                ..
            } => perms.clone(),
            EntityDiff::Changed { changes, .. } => changes
                .iter()
                .filter_map(|c| match c {
                    Change::PermAdded { entry, .. } => Some(entry.clone()),
                    Change::PermChanged { new, .. } => Some(new.clone()),
                    _ => None,
                })
                .collect(),
            EntityDiff::Removed { .. } => continue,
        };
        if perms.is_empty() {
            continue;
        }
        let key = key_of(e).to_owned();
        let Some((path, cldbid)) = parse_pair_key(&key) else {
            continue;
        };
        let leaf = leaf_of(&path).to_owned();
        out.push(RawStep::new(
            PlanOp::SetChannelClientPerms {
                path: path.clone(),
                cldbid,
                perms: strip_ids(perms),
            },
            format!("channel '{path}' cldbid {cldbid}"),
            vec![("channel", leaf)],
        ));
    }
    out
}

/// Fase 4: permisos directos de cliente (nivel 2) ALTAS y CAMBIOS.
fn client_perm_steps(section: &[EntityDiff<crate::diff::ClientPermsData>]) -> Vec<RawStep> {
    use crate::diff::{Change, ClientPermsData};
    let mut out = Vec::new();
    for e in section {
        let (perms, nickname): (Vec<PermEntry>, Option<String>) = match e {
            EntityDiff::Added {
                value: ClientPermsData { perms, nickname },
                ..
            } => (perms.clone(), Some(nickname.clone())),
            EntityDiff::Changed { changes, .. } => (
                changes
                    .iter()
                    .filter_map(|c| match c {
                        Change::PermAdded { entry, .. } => Some(entry.clone()),
                        Change::PermChanged { new, .. } => Some(new.clone()),
                        _ => None,
                    })
                    .collect(),
                None, // el `Changed` no trae nickname; G5 vivo lo valida
            ),
            EntityDiff::Removed { .. } => continue,
        };
        if perms.is_empty() {
            continue;
        }
        let cldbid = key_of(e).parse::<u32>().unwrap_or(0);
        let entity = match nickname.as_deref() {
            Some(n) if !n.is_empty() => format!("cldbid {cldbid} '{n}'"),
            _ => format!("cldbid {cldbid}"),
        };
        let g5 = nickname
            .filter(|n| !n.is_empty())
            .map(|n| vec![("client", n)])
            .unwrap_or_default();
        out.push(RawStep::new(
            PlanOp::SetClientPerms {
                cldbid,
                perms: strip_ids(perms),
            },
            entity,
            g5,
        ));
    }
    out
}

/// Fase 5/7: altas (`add = true`) y bajas (`add = false`) de miembros de
/// grupos de SERVIDOR (los grupos de canal no tienen miembros: van por
/// asignaciones). Para un grupo que se BORRA, quitar a sus miembros va
/// ANTES del `DeleteGroup` (que sale con `force = false`).
fn member_steps(section: &[EntityDiff<crate::diff::GroupData>], add: bool) -> Vec<RawStep> {
    use crate::diff::{Change, GroupData};
    let mut out = Vec::new();
    for e in section {
        let members: Vec<(u32, String)> = match e {
            EntityDiff::Added {
                value: GroupData { members, .. },
                ..
            } if add => members
                .iter()
                .map(|m| (m.cldbid, m.nickname.clone()))
                .collect(),
            EntityDiff::Removed {
                value: GroupData { members, .. },
                ..
            } if !add => members
                .iter()
                .map(|m| (m.cldbid, m.nickname.clone()))
                .collect(),
            EntityDiff::Changed { changes, .. } => changes
                .iter()
                .filter_map(|c| match c {
                    Change::MemberAdded { cldbid, nickname } if add => {
                        Some((*cldbid, nickname.clone()))
                    }
                    Change::MemberRemoved { cldbid, nickname } if !add => {
                        Some((*cldbid, nickname.clone()))
                    }
                    _ => None,
                })
                .collect(),
            _ => continue,
        };
        let name = key_of(e).to_owned();
        for (cldbid, nickname) in members {
            let op = if add {
                PlanOp::AddGroupMember {
                    sgid_name: name.clone(),
                    cldbid,
                    nickname: nickname.clone(),
                }
            } else {
                PlanOp::RemoveGroupMember {
                    sgid_name: name.clone(),
                    cldbid,
                    nickname: nickname.clone(),
                }
            };
            out.push(RawStep::new(
                op,
                format!("server group '{name}' member cldbid {cldbid} '{nickname}'"),
                vec![("server group", name.clone()), ("client", nickname)],
            ));
        }
    }
    out
}

/// Fase 5: altas de asignaciones de grupo de canal. Sin nombre de grupo
/// resoluble no hay paso posible → warning.
fn assignment_add_steps(added: &[AssignmentChange], warnings: &mut Vec<String>) -> Vec<RawStep> {
    let mut out = Vec::new();
    for c in added {
        let Some(group_name) = c.group_name.clone() else {
            warnings.push(format!(
                "assignment of cgid {} to cldbid {} on channel '{}' cannot be planned: the \
                 channel group name could not be resolved; skipped",
                c.cgid, c.cldbid, c.channel_path
            ));
            continue;
        };
        let leaf = leaf_of(&c.channel_path).to_owned();
        let path = c.channel_path.clone();
        let cldbid = c.cldbid;
        out.push(RawStep::new(
            PlanOp::AssignChannelGroup {
                path: path.clone(),
                cgid_name: group_name.clone(),
                cldbid,
            },
            format!("channel '{path}' cldbid {cldbid} -> channel group '{group_name}'"),
            // G5 sólo sobre el canal: los grupos de canal son entidades
            // compartidas (p. ej. "Channel Admin" del creador) y nunca llevan
            // prefijo; la asignación cambia (canal, cliente), no el grupo.
            vec![("channel", leaf)],
        ));
    }
    out
}

/// Fase 7: las BAJAS de asignaciones no son expresables en v1 (no existe op
/// de desasignación) → warning por cada una.
fn assignment_remove_warnings(removed: &[AssignmentChange], warnings: &mut Vec<String>) {
    for c in removed {
        warnings.push(format!(
            "channel-group assignment on channel '{}' (cgid {}, cldbid {}) cannot be removed \
             by v1 plans (no unassign operation); it will remain in place",
            c.channel_path, c.cgid, c.cldbid
        ));
    }
}

/// Fase 6: ajustes del servidor. Bajas de claves (`new = None`) no son
/// expresables con `serveredit` → warning.
fn server_setting_steps(server: &[SettingChange], warnings: &mut Vec<String>) -> Vec<RawStep> {
    let mut out = Vec::new();
    for c in server {
        match &c.new {
            Some(value) => out.push(RawStep::new(
                PlanOp::SetServerSetting {
                    key: c.key.clone(),
                    value: value.clone(),
                },
                c.key.clone(),
                Vec::new(),
            )),
            None => warnings.push(format!(
                "server setting '{}' was removed in the desired state but cannot be unset \
                 via serveredit; skipped",
                c.key
            )),
        }
    }
    out
}

/// Fase 7a: bajas de permisos cliente-en-canal (nivel 5).
fn channel_client_perm_remove_steps(
    section: &[EntityDiff<crate::diff::ChannelClientPermsData>],
) -> Vec<RawStep> {
    use crate::diff::{Change, ChannelClientPermsData};
    let mut out = Vec::new();
    for e in section {
        let names: Vec<String> = match e {
            EntityDiff::Removed {
                value: ChannelClientPermsData { perms, .. },
                ..
            } => perms.iter().map(|p| p.name.clone()).collect(),
            EntityDiff::Changed { changes, .. } => changes
                .iter()
                .filter_map(|c| match c {
                    Change::PermRemoved { name, .. } => Some(name.clone()),
                    _ => None,
                })
                .collect(),
            EntityDiff::Added { .. } => continue,
        };
        if names.is_empty() {
            continue;
        }
        let Some((path, cldbid)) = parse_pair_key(key_of(e)) else {
            continue;
        };
        let leaf = leaf_of(&path).to_owned();
        out.push(RawStep::new(
            PlanOp::RemoveChannelClientPerms {
                path: path.clone(),
                cldbid,
                names,
            },
            format!("channel '{path}' cldbid {cldbid}"),
            vec![("channel", leaf)],
        ));
    }
    out
}

/// Fase 7b: bajas de permisos directos de cliente (nivel 2).
fn client_perm_remove_steps(section: &[EntityDiff<crate::diff::ClientPermsData>]) -> Vec<RawStep> {
    use crate::diff::{Change, ClientPermsData};
    let mut out = Vec::new();
    for e in section {
        let (names, nickname): (Vec<String>, Option<String>) = match e {
            EntityDiff::Removed {
                value: ClientPermsData { perms, nickname },
                ..
            } => (
                perms.iter().map(|p| p.name.clone()).collect(),
                Some(nickname.clone()),
            ),
            EntityDiff::Changed { changes, .. } => (
                changes
                    .iter()
                    .filter_map(|c| match c {
                        Change::PermRemoved { name, .. } => Some(name.clone()),
                        _ => None,
                    })
                    .collect(),
                None,
            ),
            EntityDiff::Added { .. } => continue,
        };
        if names.is_empty() {
            continue;
        }
        let Ok(cldbid) = key_of(e).parse::<u32>() else {
            continue;
        };
        let entity = match nickname.as_deref() {
            Some(n) if !n.is_empty() => format!("cldbid {cldbid} '{n}'"),
            _ => format!("cldbid {cldbid}"),
        };
        let g5 = nickname
            .filter(|n| !n.is_empty())
            .map(|n| vec![("client", n)])
            .unwrap_or_default();
        out.push(RawStep::new(
            PlanOp::RemoveClientPerms { cldbid, names },
            entity,
            g5,
        ));
    }
    out
}

/// Fase 7e: bajas de permisos de canal (nivel 3) sobre canales que siguen
/// existiendo (los permisos de un canal ELIMINADO se van con él).
fn channel_perm_remove_steps(section: &[EntityDiff<crate::diff::ChannelData>]) -> Vec<RawStep> {
    use crate::diff::Change;
    let mut out = Vec::new();
    for e in section {
        let EntityDiff::Changed { key, changes } = e else {
            continue;
        };
        if matches!(changes.as_slice(), [Change::ChannelMoved { .. }]) {
            continue;
        }
        let names: Vec<String> = changes
            .iter()
            .filter_map(|c| match c {
                Change::PermRemoved { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect();
        if names.is_empty() {
            continue;
        }
        let leaf = leaf_of(key).to_owned();
        out.push(RawStep::new(
            PlanOp::RemoveChannelPerms {
                path: key.clone(),
                names,
            },
            format!("channel '{key}'"),
            vec![("channel", leaf)],
        ));
    }
    out
}

/// Fase 7f: borrar canales HIJOS PRIMERO (mayor profundidad de ruta antes) y
/// con `force = true` + warning si el canal tiene hijos EN `current` (aunque
/// éstos también se borren, el plan pide force explícito). Los ocupantes no
/// son observables desde el snapshot.
fn channel_delete_steps(
    section: &[EntityDiff<crate::diff::ChannelData>],
    current: &Snapshot,
    warnings: &mut Vec<String>,
) -> Vec<RawStep> {
    let current_paths: Vec<String> = current
        .channels
        .iter()
        .filter_map(|c| channel_path(current, c.cid))
        .collect();
    let mut removed: Vec<&EntityDiff<crate::diff::ChannelData>> = section.iter().collect();
    removed.retain(|e| matches!(e, EntityDiff::Removed { .. }));
    // Hijos primero: más `/` en la ruta va antes; empate → por ruta.
    removed.sort_by(|a, b| {
        key_of(b)
            .matches('/')
            .count()
            .cmp(&key_of(a).matches('/').count())
            .then_with(|| key_of(a).cmp(key_of(b)))
    });
    let mut out = Vec::new();
    for e in removed {
        let path = key_of(e).to_owned();
        let has_children = current_paths.iter().any(|p| is_ancestor(&path, p));
        if has_children {
            warnings.push(format!(
                "channel '{path}' has sub-channels in the current server: planned with \
                 force=1 (the whole subtree is lost)"
            ));
        }
        let leaf = leaf_of(&path).to_owned();
        out.push(RawStep::new(
            PlanOp::DeleteChannel {
                path: path.clone(),
                force: has_children,
            },
            format!("channel '{path}'"),
            vec![("channel", leaf)],
        ));
    }
    out
}

/// Fase 7g: borrar grupos AL FINAL (los miembros ya se quitaron en la fase
/// 7c), siempre `force = false`.
fn group_delete_steps(
    section: &[EntityDiff<crate::diff::GroupData>],
    kind: GroupKind,
) -> Vec<RawStep> {
    section
        .iter()
        .filter_map(|e| match e {
            EntityDiff::Removed { key, .. } => Some(RawStep::new(
                PlanOp::DeleteGroup {
                    kind,
                    name: key.clone(),
                    force: false,
                },
                group_entity(kind, key),
                vec![("group", key.clone())],
            )),
            _ => None,
        })
        .collect()
}

/// Clave compuesta `"{ruta}#{cldbid}"` → `(ruta, cldbid)`.
fn parse_pair_key(key: &str) -> Option<(String, u32)> {
    let (path, cldbid) = key.rsplit_once('#')?;
    Some((path.to_owned(), cldbid.parse::<u32>().ok()?))
}

// -------------------------------------------------- guards estáticos ----

/// Guards estáticos de UN paso, en el orden del GuardedApi vivo:
/// G5 (nombres) → G1 (default) → G2 (protegidos) → G3 (no perder acceso).
fn check_step(raw: &RawStep, current: &Snapshot, guard: &GuardConfig) -> Result<(), PlanError> {
    check_g5(raw, guard)?;
    check_g1(raw, current)?;
    check_g2(raw, current, guard)?;
    check_g3(raw, current, guard)?;
    Ok(())
}

/// G5: en modo test sólo entidades con el prefijo; `SetServerSetting`
/// bloqueado SIEMPRE.
fn check_g5(raw: &RawStep, guard: &GuardConfig) -> Result<(), PlanError> {
    if !guard.test_mode {
        return Ok(());
    }
    if matches!(raw.op, PlanOp::SetServerSetting { .. }) {
        return Err(blocked(
            "G5",
            "server-level settings are not '[mcp-test] …' test entities: server_edit is \
             blocked entirely in test mode (G5)",
        ));
    }
    for (what, name) in &raw.g5_names {
        if !name.starts_with(&guard.test_prefix) {
            let prefix = &guard.test_prefix;
            return Err(blocked(
                "G5",
                format!(
                    "{what} '{name}' does not start with the test prefix '{prefix}' \
                     (G5: test mode only allows changes on '{prefix} …' test entities)"
                ),
            ));
        }
    }
    Ok(())
}

/// G1: prohibido borrar el canal por defecto o cualquier ANCESTRO suyo
/// (borrar un padre arrastra al default).
fn check_g1(raw: &RawStep, current: &Snapshot) -> Result<(), PlanError> {
    let PlanOp::DeleteChannel { path, .. } = &raw.op else {
        return Ok(());
    };
    let Some(default_path) = default_channel_path(current) else {
        return Ok(());
    };
    if path == &default_path || is_ancestor(path, &default_path) {
        return Err(blocked(
            "G1",
            format!(
                "channel '{path}' is the default channel ('{default_path}') or one of its \
                 ancestors: deleting it would also delete the default channel (G1: the \
                 default channel and all its ancestors can never be deleted)"
            ),
        ));
    }
    Ok(())
}

/// G2: bloqueo total sobre los grupos protegidos (por NOMBRE, resuelto desde
/// `current`) y sobre las claves de grupo por defecto apuntando a un id
/// protegido.
fn check_g2(raw: &RawStep, current: &Snapshot, guard: &GuardConfig) -> Result<(), PlanError> {
    let touched: Option<&String> = match &raw.op {
        PlanOp::RenameGroup {
            kind: GroupKind::Server,
            name,
            ..
        }
        | PlanOp::DeleteGroup {
            kind: GroupKind::Server,
            name,
            ..
        }
        | PlanOp::SetGroupPerms {
            kind: GroupKind::Server,
            name,
            ..
        }
        | PlanOp::RemoveGroupPerms {
            kind: GroupKind::Server,
            name,
            ..
        } => Some(name),
        PlanOp::CopyGroup {
            kind: GroupKind::Server,
            from,
            ..
        } => Some(from),
        PlanOp::AddGroupMember { sgid_name, .. } | PlanOp::RemoveGroupMember { sgid_name, .. } => {
            Some(sgid_name)
        }
        _ => None,
    };
    if let Some(name) = touched
        && protected_group_names(current, guard).contains(&name.as_str())
    {
        return Err(blocked(
            "G2",
            format!(
                "'{name}' is a protected Server Admin group: it can never be renamed, \
                 deleted, re-permissioned, copied or given/removed members (G2)"
            ),
        ));
    }
    if let PlanOp::SetServerSetting { key, value } = &raw.op
        && DEFAULT_GROUP_KEYS.contains(&key.as_str())
        && let Ok(sgid) = value.trim().parse::<u32>()
        && guard.protected_server_groups.contains(&sgid)
    {
        return Err(blocked(
            "G2",
            format!(
                "{key}={sgid} would make a protected Server Admin group the default group \
                 handed to every new client (G2: the default group must never point at a \
                 protected group)"
            ),
        ));
    }
    Ok(())
}

/// G3: no perder el acceso — permisos de cliente/cliente-en-canal del
/// EDITOR; quitar al EDITOR de SUS grupos; bajar/quitar críticos en grupos
/// del EDITOR (valor viejo leído de `current`); nivel de seguridad por
/// encima del nuestro.
fn check_g3(raw: &RawStep, current: &Snapshot, guard: &GuardConfig) -> Result<(), PlanError> {
    let editor = guard.editor_cldbid;
    // (a) permisos de cliente/cliente-en-canal del EDITOR: ni tocar.
    let client_touched = match &raw.op {
        PlanOp::SetClientPerms { cldbid, .. }
        | PlanOp::RemoveClientPerms { cldbid, .. }
        | PlanOp::SetChannelClientPerms { cldbid, .. }
        | PlanOp::RemoveChannelClientPerms { cldbid, .. } => Some(*cldbid),
        _ => None,
    };
    if let Some(cldbid) = client_touched
        && editor != 0
        && cldbid == editor
    {
        return Err(blocked(
            "G3",
            format!(
                "target is the editor itself (cldbid {editor}): its client permissions must \
                 never be touched (G3: the editor must not lose access)"
            ),
        ));
    }
    match &raw.op {
        // (b) quitar al EDITOR de uno de SUS grupos…
        PlanOp::RemoveGroupMember {
            sgid_name, cldbid, ..
        } => {
            if editor != 0
                && *cldbid == editor
                && resolve_group_id(current, GroupKind::Server, sgid_name)
                    .is_some_and(|sgid| guard.editor_groups.contains(&sgid))
            {
                return Err(blocked(
                    "G3",
                    format!(
                        "would remove the editor itself (cldbid {editor}) from its server \
                         group '{sgid_name}' (G3: the editor must never be removed from its \
                         own groups — that is how access is lost)"
                    ),
                ));
            }
        }
        // …o BORRAR uno de SUS grupos (lo expulsa y destruye sus críticos;
        // espejo de `GuardedApi::check_g3_editor_group_delete`; el G2 del
        // grupo protegido dispara antes en `check_step`).
        PlanOp::DeleteGroup {
            kind: GroupKind::Server,
            name,
            ..
        } => {
            if let Some(sgid) = resolve_group_id(current, GroupKind::Server, name)
                && guard.editor_groups.contains(&sgid)
            {
                return Err(blocked(
                    "G3",
                    format!(
                        "would delete the editor's server group '{name}' (sgid {sgid}): \
                         deleting it evicts the editor from the group and destroys its \
                         critical permissions (G3: the editor must never lose access)"
                    ),
                ));
            }
        }
        // (c) críticos en grupos del EDITOR: sólo subir/añadir.
        PlanOp::SetGroupPerms {
            kind: GroupKind::Server,
            name,
            perms,
        } => {
            if let Some(sgid) = resolve_group_id(current, GroupKind::Server, name)
                && guard.editor_groups.contains(&sgid)
            {
                check_editor_group_set(current, sgid, name, perms)?;
            }
        }
        PlanOp::RemoveGroupPerms {
            kind: GroupKind::Server,
            name,
            names,
        } => {
            if let Some(sgid) = resolve_group_id(current, GroupKind::Server, name)
                && guard.editor_groups.contains(&sgid)
            {
                for perm_name in names {
                    if CriticalPerms::embedded().matches(perm_name) {
                        let norm = Catalog::normalize(perm_name);
                        return Err(blocked(
                            "G3",
                            format!(
                                "would remove critical permission '{norm}' from the editor's \
                                 server group '{name}' (G3: critical permissions on the \
                                 editor's groups may only be raised or added, never lowered \
                                 or removed)"
                            ),
                        ));
                    }
                }
            }
        }
        // (d) nivel de seguridad exigido por encima de nuestras identidades.
        PlanOp::SetServerSetting { key, value } => {
            if key == SECURITY_LEVEL_KEY
                && let Ok(level) = value.trim().parse::<i64>()
                && level > guard.identity_security_level as i64
            {
                let ours = guard.identity_security_level;
                return Err(blocked(
                    "G3",
                    format!(
                        "{SECURITY_LEVEL_KEY}={level} exceeds our identity security level \
                         ({ours}): a higher requirement would lock our identities out \
                         (G3: the required security level may only be set at or below ours)"
                    ),
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

/// G3(c) para `SetGroupPerms` en un grupo del EDITOR: un crítico sólo puede
/// subir o añadirse; bajarlo (comparando con el valor VIEJO de `current`) o
/// NEGARLO (`negated: true`: niega el permiso aunque el valor no baje)
/// bloquea. Espejo de `GuardedApi::check_g3_editor_group_set` (cubre tanto
/// las entradas `PermAdded` como las `PermChanged` — ambas acaban como entradas
/// del set).
fn check_editor_group_set(
    current: &Snapshot,
    sgid: u32,
    group_name: &str,
    perms: &[PermEntry],
) -> Result<(), PlanError> {
    let critical = CriticalPerms::embedded();
    let existing: BTreeMap<String, i64> = current
        .server_groups
        .iter()
        .find(|g| g.id == sgid)
        .map(|g| {
            g.perms
                .iter()
                .map(|e| (Catalog::normalize(&e.name), e.value.raw()))
                .collect()
        })
        .unwrap_or_default();
    for entry in perms {
        if !critical.matches(&entry.name) {
            continue;
        }
        let norm = Catalog::normalize(&entry.name);
        if entry.negated {
            return Err(blocked(
                "G3",
                format!(
                    "would negate critical permission '{norm}' on the editor's server group \
                     '{group_name}' (sgid {sgid}): a negated entry denies the permission \
                     even at the same value (G3: critical permissions on the editor's \
                     groups may only be raised or added, never lowered, negated or removed)"
                ),
            ));
        }
        let new_raw = entry.value.raw();
        if let Some(cur_raw) = existing.get(&norm)
            && *cur_raw > new_raw
        {
            return Err(blocked(
                "G3",
                format!(
                    "would lower critical permission '{norm}' on the editor's server group \
                     '{group_name}' (sgid {sgid}) from {cur_raw} to {new_raw} (G3: critical \
                     permissions on the editor's groups may only be raised or added, never \
                     lowered or removed)"
                ),
            ));
        }
    }
    Ok(())
}

// ------------------------------------------------------- fingerprint ----

/// Proyección canónica para [`ChangePlan::state_fingerprint`]: campos
/// ordenados, sin `captured_at` (el reloj NO es estado) ni version/platform
/// (info del binario, no estado editable). Entradas de permiso COMPLETAS
/// (nombre + valor + negated + skip): un cambio de valor mueve la huella.
#[derive(Serialize)]
struct Fingerprint {
    schema_version: u32,
    server: FpServer,
    channels: Vec<FpChannel>,
    server_groups: Vec<FpGroup>,
    channel_groups: Vec<FpGroup>,
    assignments: Vec<(u32, u32, u32)>,
    client_perms: Vec<FpClient>,
    channel_client_perms: Vec<FpChannelClient>,
}

#[derive(Serialize)]
struct FpServer {
    name: String,
    welcome: String,
    properties: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct FpChannel {
    cid: u32,
    parent: Option<u32>,
    name: String,
    props: ChannelProps,
    perms: Vec<FpPerm>,
}

#[derive(Serialize)]
struct FpGroup {
    id: u32,
    name: String,
    #[serde(rename = "type")]
    type_: Option<u32>,
    perms: Vec<FpPerm>,
    members: Vec<FpMember>,
}

#[derive(Serialize)]
struct FpMember {
    cldbid: u32,
    nickname: String,
}

#[derive(Serialize)]
struct FpClient {
    cldbid: u32,
    perms: Vec<FpPerm>,
}

#[derive(Serialize)]
struct FpChannelClient {
    cid: u32,
    cldbid: u32,
    perms: Vec<FpPerm>,
}

#[derive(Serialize)]
struct FpPerm {
    name: String,
    value: i64,
    negated: bool,
    skip: bool,
}

impl From<&PermEntry> for FpPerm {
    fn from(e: &PermEntry) -> Self {
        Self {
            name: e.name.clone(),
            value: e.value.raw(),
            negated: e.negated,
            skip: e.skip,
        }
    }
}

/// Entradas de permiso ordenadas por nombre (canonidad).
fn sorted_perms(perms: &[PermEntry]) -> Vec<FpPerm> {
    let mut sorted: Vec<&PermEntry> = perms.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    sorted.iter().map(|e| FpPerm::from(*e)).collect()
}

fn fingerprint_projection(current: &Snapshot) -> Fingerprint {
    let mut channels: Vec<FpChannel> = current
        .channels
        .iter()
        .map(|c| FpChannel {
            cid: c.cid,
            parent: c.parent,
            name: c.name.clone(),
            props: c.props.clone(),
            perms: sorted_perms(&c.perms),
        })
        .collect();
    channels.sort_by_key(|c| c.cid);

    fn group_fp(groups: &[crate::snapshot::GroupSnapshot]) -> Vec<FpGroup> {
        let mut out: Vec<FpGroup> = groups
            .iter()
            .map(|g| FpGroup {
                id: g.id,
                name: g.name.clone(),
                type_: g.type_,
                perms: sorted_perms(&g.perms),
                members: g
                    .members
                    .iter()
                    .map(|m| FpMember {
                        cldbid: m.cldbid,
                        nickname: m.nickname.clone(),
                    })
                    .collect(),
            })
            .collect();
        out.sort_by_key(|g| g.id);
        out
    }

    let mut assignments: Vec<(u32, u32, u32)> = current
        .assignments
        .iter()
        .map(|a| (a.cid, a.cgid, a.cldbid))
        .collect();
    assignments.sort_unstable();

    let mut client_perms: Vec<FpClient> = current
        .client_perms
        .iter()
        .map(|c| FpClient {
            cldbid: c.cldbid,
            perms: sorted_perms(&c.perms),
        })
        .collect();
    client_perms.sort_by_key(|c| c.cldbid);

    let mut channel_client_perms: Vec<FpChannelClient> = current
        .channel_client_perms
        .iter()
        .map(|c| FpChannelClient {
            cid: c.cid,
            cldbid: c.cldbid,
            perms: sorted_perms(&c.perms),
        })
        .collect();
    channel_client_perms.sort_by_key(|c| (c.cid, c.cldbid));

    Fingerprint {
        schema_version: current.schema_version,
        server: FpServer {
            name: current.server.name.clone(),
            welcome: current.server.welcome.clone(),
            properties: current.server.properties.clone(),
        },
        channels,
        server_groups: group_fp(&current.server_groups),
        channel_groups: group_fp(&current.channel_groups),
        assignments,
        client_perms,
        channel_client_perms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ServerInfo;
    use crate::diff::{AssignmentDiff, ChannelData, GroupData, diff};
    use crate::model::PermValue;
    use crate::snapshot::{
        ChannelGroupAssignment, ChannelSnapshot, ClientPerms, GroupSnapshot, MemberEntry,
    };
    use std::collections::BTreeMap;

    // ---- Ayudas de siembra ----

    fn entry(name: &str, value: i64) -> PermEntry {
        PermEntry {
            name: name.to_owned(),
            id: None,
            value: PermValue::Int(value),
            negated: false,
            skip: false,
        }
    }

    fn entry_id(name: &str, value: i64, id: u32) -> PermEntry {
        let mut e = entry(name, value);
        e.id = Some(id);
        e
    }

    fn entry_b(name: &str, value: bool) -> PermEntry {
        PermEntry {
            name: name.to_owned(),
            id: None,
            value: PermValue::Bool(value),
            negated: false,
            skip: false,
        }
    }

    fn server_info(name: &str) -> ServerInfo {
        ServerInfo {
            version: "1.5.6".into(),
            platform: "Linux".into(),
            name: name.to_owned(),
            welcome: "hello".into(),
            properties: BTreeMap::new(),
        }
    }

    fn snap() -> Snapshot {
        Snapshot {
            schema_version: Snapshot::SCHEMA_VERSION,
            captured_at: 0,
            // Fase 5 §A: ámbito de captura (None = completa, histórico).
            scope: None,
            server: server_info("Test"),
            channels: Vec::new(),
            server_groups: Vec::new(),
            channel_groups: Vec::new(),
            assignments: Vec::new(),
            client_perms: Vec::new(),
            channel_client_perms: Vec::new(),
        }
    }

    fn chan(cid: u32, parent: Option<u32>, name: &str) -> ChannelSnapshot {
        ChannelSnapshot {
            cid,
            parent,
            order: None,
            name: name.to_owned(),
            props: ChannelProps {
                flag_permanent: Some(true),
                ..ChannelProps::default()
            },
            perms: Vec::new(),
        }
    }

    fn chan_default(cid: u32, parent: Option<u32>, name: &str) -> ChannelSnapshot {
        let mut c = chan(cid, parent, name);
        c.props.flag_default = Some(true);
        c
    }

    fn chan_with_perms(
        cid: u32,
        parent: Option<u32>,
        name: &str,
        perms: Vec<PermEntry>,
    ) -> ChannelSnapshot {
        let mut c = chan(cid, parent, name);
        c.perms = perms;
        c
    }

    fn grp(id: u32, name: &str) -> GroupSnapshot {
        GroupSnapshot {
            id,
            name: name.to_owned(),
            type_: Some(1),
            perms: Vec::new(),
            members: Vec::new(),
        }
    }

    fn member(cldbid: u32, nickname: &str) -> MemberEntry {
        MemberEntry {
            cldbid,
            uid: None,
            nickname: nickname.to_owned(),
        }
    }

    // ---- Ayudas para diffs (construidos a mano cuando el differ no puede
    // producir el caso, p. ej. ciclos) ----

    fn cdata(name: &str, parent_path: Option<&str>) -> ChannelData {
        ChannelData {
            parent_path: parent_path.map(str::to_owned),
            name: name.to_owned(),
            order: None,
            props: ChannelProps {
                flag_permanent: Some(true),
                ..ChannelProps::default()
            },
            perms: Vec::new(),
        }
    }

    fn gdata(perms: Vec<PermEntry>, members: Vec<MemberEntry>) -> GroupData {
        GroupData {
            type_: Some(1),
            perms,
            members,
        }
    }

    fn added<T>(key: &str, value: T) -> EntityDiff<T> {
        EntityDiff::Added {
            key: key.to_owned(),
            value,
        }
    }

    fn removed<T>(key: &str, value: T) -> EntityDiff<T> {
        EntityDiff::Removed {
            key: key.to_owned(),
            value,
        }
    }

    fn changed<T>(key: &str, changes: Vec<Change>) -> EntityDiff<T> {
        EntityDiff::Changed {
            key: key.to_owned(),
            changes,
        }
    }

    fn empty_diff() -> SnapshotDiff {
        SnapshotDiff {
            server: Vec::new(),
            channels: Vec::new(),
            server_groups: Vec::new(),
            channel_groups: Vec::new(),
            assignments: AssignmentDiff::default(),
            client_perms: Vec::new(),
            channel_client_perms: Vec::new(),
        }
    }

    fn base_guard() -> GuardConfig {
        GuardConfig::default()
    }

    fn plan_of(d: &SnapshotDiff, current: &Snapshot, guard: &GuardConfig) -> ChangePlan {
        plan_from_diff_at(d, current, guard, 1_700_000_000).expect("plan builds")
    }

    fn plan_err(d: &SnapshotDiff, current: &Snapshot, guard: &GuardConfig) -> PlanError {
        plan_from_diff_at(d, current, guard, 0).expect_err("plan must fail")
    }

    fn assert_blocked(e: &PlanError, rule: &str) {
        match e {
            PlanError::Blocked { rule: r, reason } => {
                assert_eq!(r, rule, "wrong rule, reason: {reason}");
            }
            other => panic!("expected Blocked({rule}), got {other:?}"),
        }
    }

    /// Índice del primer paso que cumple el predicado (con volcado del plan
    /// si falta, para depurar los asserts).
    fn idx(plan: &ChangePlan, pred: impl Fn(&PlanOp) -> bool) -> usize {
        plan.steps
            .iter()
            .position(|s| pred(&s.op))
            .unwrap_or_else(|| panic!("step present in plan; got:\n{}", plan.render()))
    }

    // ---- Orden global del plan ----

    #[test]
    fn order_respects_all_phase_boundaries() {
        let mut a = snap();
        a.channels = vec![
            chan_default(1, None, "Lobby"),
            chan(2, Some(1), "Old"),
            chan(3, Some(2), "Kid"),
        ];
        a.server_groups = vec![
            grp(9, "Server Admin"),
            GroupSnapshot {
                members: vec![member(2, "Alicia")],
                ..grp(11, "Crew")
            },
        ];
        a.channel_groups = vec![grp(21, "Host")];

        let mut b = snap();
        b.server.welcome = "new welcome".into();
        b.channels = vec![
            chan_default(1, None, "Lobby"),
            chan(2, Some(1), "Old"),
            chan(4, None, "[mcp-test] Extra"),
            chan_with_perms(5, Some(4), "Sub", vec![entry("i_client_talk_power", 5)]),
        ];
        b.server_groups = vec![
            grp(9, "Server Admin"),
            GroupSnapshot {
                perms: vec![entry("i_client_talk_power", 25)],
                members: vec![member(2, "Alicia"), member(4, "Cid")],
                ..grp(11, "Crew")
            },
            GroupSnapshot {
                perms: vec![entry_b("b_video_screen", true)],
                members: vec![member(3, "Bob")],
                ..grp(30, "[mcp-test] VIP")
            },
        ];
        b.channel_groups = vec![grp(21, "Host"), grp(22, "[mcp-test] CG")];
        b.assignments = vec![ChannelGroupAssignment {
            cid: 4,
            cgid: 21,
            cldbid: 2,
        }];
        b.client_perms = vec![ClientPerms {
            cldbid: 2,
            nickname: "Alicia".into(),
            perms: vec![entry_b("b_video_screen", true)],
        }];

        let d = diff(&a, &b);
        let plan = plan_of(&d, &a, &base_guard());
        assert!(
            plan.warnings.is_empty(),
            "no warnings expected, got: {:?}",
            plan.warnings
        );

        // ids consecutivos 0..n
        for (i, s) in plan.steps.iter().enumerate() {
            assert_eq!(s.id, i);
        }

        let create_extra = idx(
            &plan,
            |op| matches!(op, PlanOp::CreateChannel { path, .. } if path == "[mcp-test] Extra"),
        );
        let create_sub = idx(
            &plan,
            |op| matches!(op, PlanOp::CreateChannel { path, .. } if path == "[mcp-test] Extra/Sub"),
        );
        let perms_sub = idx(
            &plan,
            |op| matches!(op, PlanOp::SetChannelPerms { path, .. } if path == "[mcp-test] Extra/Sub"),
        );
        let member_bob = idx(&plan, |op| {
            matches!(op, PlanOp::AddGroupMember { sgid_name, cldbid, .. }
                if sgid_name == "[mcp-test] VIP" && *cldbid == 3)
        });
        let member_cid = idx(
            &plan,
            |op| matches!(op, PlanOp::AddGroupMember { sgid_name, cldbid, .. } if sgid_name == "Crew" && *cldbid == 4),
        );
        let setting = idx(
            &plan,
            |op| matches!(op, PlanOp::SetServerSetting { key, .. } if key == "virtualserver_welcomemessage"),
        );
        let delete_kid = idx(
            &plan,
            |op| matches!(op, PlanOp::DeleteChannel { path, .. } if path == "Lobby/Old/Kid"),
        );

        // grupos antes que permisos de grupo; permisos de grupo antes que
        // canales; padres antes que hijos; permisos de canal tras los
        // creates; miembros después; ajustes después; borrados AL FINAL.
        let first_create_group = idx(&plan, |op| matches!(op, PlanOp::CreateGroup { .. }));
        let last_group_perms = plan
            .steps
            .iter()
            .filter(|s| {
                matches!(
                    s.op,
                    PlanOp::SetGroupPerms { .. } | PlanOp::RemoveGroupPerms { .. }
                )
            })
            .map(|s| s.id)
            .max()
            .expect("group perm steps exist (VIP perms + Crew perms)");
        assert!(first_create_group < last_group_perms);
        assert!(
            last_group_perms < create_extra,
            "group perms before channel creates"
        );
        assert!(create_extra < create_sub, "parents created before children");
        assert!(
            create_sub < perms_sub,
            "channel perms after channel creates"
        );
        assert!(
            perms_sub < member_bob.min(member_cid),
            "member adds after channel perms"
        );
        assert!(
            member_bob.max(member_cid) < setting,
            "settings after members"
        );
        assert!(setting < delete_kid, "deletions LAST");
        assert_eq!(
            plan.steps.len(),
            delete_kid + 1,
            "the delete is the last step"
        );
        assert!(plan.steps[delete_kid].destructive);
        match &plan.steps[delete_kid].op {
            PlanOp::DeleteChannel { force, .. } => {
                assert!(!force, "Kid has no children in current: force=false")
            }
            other => panic!("expected DeleteChannel, got {other:?}"),
        }
    }

    // ---- Ciclos ----

    #[test]
    fn cycle_in_added_channel_graph_is_rejected() {
        // `diff()` jamás puede producir esto (deriva parent_path de la propia
        // ruta, que siempre encoge); el check es DEFENSIVO para cualquier
        // productor futuro de diffs (plantillas/restore manual).
        let mut d = empty_diff();
        d.channels = vec![
            added("Alpha", cdata("Alpha", Some("Beta"))),
            added("Beta", cdata("Beta", Some("Alpha"))),
        ];
        let e = plan_err(&d, &snap(), &base_guard());
        match e {
            PlanError::Cycle(msg) => {
                assert!(msg.contains("Alpha") && msg.contains("Beta"), "got: {msg}");
            }
            other => panic!("expected Cycle, got {other:?}"),
        }
    }

    // ---- Movimientos y renombres ----

    #[test]
    fn channel_moved_becomes_single_move_step() {
        let mut a = snap();
        a.channels = vec![chan(1, None, "Lobby"), chan(2, Some(1), "Mover")];
        let mut b = snap();
        b.channels = vec![chan(1, None, "Lobby"), chan(2, None, "Mover")];
        let d = diff(&a, &b);
        let plan = plan_of(&d, &a, &base_guard());
        assert_eq!(plan.steps.len(), 1, "one cheap move, no delete+create");
        assert!(plan.warnings.is_empty());
        match &plan.steps[0].op {
            PlanOp::MoveChannel {
                path,
                new_parent_path,
                order,
            } => {
                assert_eq!(path, "Mover");
                assert_eq!(*new_parent_path, None);
                assert_eq!(*order, None);
            }
            other => panic!("expected MoveChannel, got {other:?}"),
        }
        assert!(!plan.steps[0].destructive);
    }

    #[test]
    fn rename_becomes_delete_create_with_warning() {
        let mut a = snap();
        a.channels = vec![chan(1, None, "Lobby"), chan(2, Some(1), "Old")];
        let mut b = snap();
        b.channels = vec![chan(1, None, "Lobby"), chan(2, Some(1), "New")];
        let d = diff(&a, &b);
        let plan = plan_of(&d, &a, &base_guard());
        assert_eq!(plan.steps.len(), 2);
        let create = idx(
            &plan,
            |op| matches!(op, PlanOp::CreateChannel { path, .. } if path == "Lobby/New"),
        );
        let delete = idx(
            &plan,
            |op| matches!(op, PlanOp::DeleteChannel { path, .. } if path == "Lobby/Old"),
        );
        assert!(create < delete, "creates before deletions");
        assert_eq!(plan.warnings.len(), 1, "one rename warning");
        assert!(
            plan.warnings[0].contains("rename") && plan.warnings[0].contains("delete+create"),
            "warning explains the v1 limitation: {:?}",
            plan.warnings[0]
        );
    }

    // ---- Borrados con hijos ----

    #[test]
    fn delete_with_children_is_forced_and_warns_children_first() {
        let mut a = snap();
        a.channels = vec![
            chan(1, None, "Lobby"),
            chan(2, Some(1), "P"),
            chan(3, Some(2), "Kid"),
        ];
        let mut b = snap();
        b.channels = vec![chan(1, None, "Lobby")];
        let d = diff(&a, &b);
        let plan = plan_of(&d, &a, &base_guard());
        assert_eq!(plan.steps.len(), 2);
        let delete_kid = idx(
            &plan,
            |op| matches!(op, PlanOp::DeleteChannel { path, .. } if path == "Lobby/P/Kid"),
        );
        let delete_p = idx(
            &plan,
            |op| matches!(op, PlanOp::DeleteChannel { path, .. } if path == "Lobby/P"),
        );
        assert!(delete_kid < delete_p, "children deleted before parents");
        match &plan.steps[delete_kid].op {
            PlanOp::DeleteChannel { force, .. } => {
                assert!(!force, "leaf without children: force=false")
            }
            other => panic!("{other:?}"),
        }
        match &plan.steps[delete_p].op {
            PlanOp::DeleteChannel { force, .. } => {
                assert!(force, "parent with children: force=true")
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(plan.warnings.len(), 1);
        assert!(
            plan.warnings[0].contains("Lobby/P") && plan.warnings[0].contains("force"),
            "got: {:?}",
            plan.warnings[0]
        );
    }

    // ---- G1 ----

    #[test]
    fn g1_blocks_default_channel_and_its_ancestors() {
        // (1) borrar el propio default: el deseado lo QUITA y conserva X.
        let mut a = snap();
        a.channels = vec![
            chan_default(1, None, "Default"),
            chan(2, None, "[mcp-test] X"),
        ];
        let mut b = snap();
        b.channels = vec![chan(2, None, "[mcp-test] X")];
        let d = diff(&a, &b);
        let e = plan_err(&d, &a, &base_guard());
        assert_blocked(&e, "G1");

        // (2) borrar un ANCESTRO del default (default anidado).
        let mut a2 = snap();
        a2.channels = vec![
            chan(5, None, "[mcp-test] Parent"),
            chan_default(1, Some(5), "Default"),
        ];
        let mut b2 = snap();
        b2.channels = vec![chan_default(1, Some(5), "Default")];
        let d2 = diff(&a2, &b2);
        let e2 = plan_err(&d2, &a2, &base_guard());
        assert_blocked(&e2, "G1");
    }

    #[test]
    fn g1_allows_unrelated_and_child_deletes() {
        // (1) borrar un canal NO relacionado.
        let mut a = snap();
        a.channels = vec![
            chan_default(1, None, "Default"),
            chan(2, None, "[mcp-test] X"),
        ];
        let mut b = snap();
        b.channels = vec![chan_default(1, None, "Default")];
        let d = diff(&a, &b);
        let plan = plan_of(&d, &a, &base_guard());
        assert!(
            matches!(&plan.steps[0].op, PlanOp::DeleteChannel { path, .. } if path == "[mcp-test] X")
        );

        // (2) borrar un HIJO del default NO es ancestro suyo: permitido.
        let mut a2 = snap();
        a2.channels = vec![
            chan_default(1, None, "Default"),
            chan(2, Some(1), "[mcp-test] Child"),
        ];
        let mut b2 = snap();
        b2.channels = vec![chan_default(1, None, "Default")];
        let d2 = diff(&a2, &b2);
        let plan2 = plan_of(&d2, &a2, &base_guard());
        assert_eq!(plan2.steps.len(), 1);
        assert!(plan2.warnings.is_empty());
    }

    // ---- G2 ----

    fn g2_current() -> Snapshot {
        let mut s = snap();
        s.server_groups = vec![grp(9, "Server Admin"), grp(10, "Normal")];
        s
    }

    fn g2_guard() -> GuardConfig {
        GuardConfig {
            protected_server_groups: vec![9],
            ..GuardConfig::default()
        }
    }

    #[test]
    fn g2_blocks_every_diff_reachable_touch_of_protected_group() {
        let current = g2_current();
        let guard = g2_guard();

        // SetGroupPerms (Changed PermAdded).
        let mut d = empty_diff();
        d.server_groups = vec![changed(
            "Server Admin",
            vec![Change::PermAdded {
                name: "i_client_talk_power".into(),
                entry: entry("i_client_talk_power", 10),
            }],
        )];
        assert_blocked(&plan_err(&d, &current, &guard), "G2");

        // RemoveGroupPerms (Changed PermRemoved).
        let mut d = empty_diff();
        d.server_groups = vec![changed(
            "Server Admin",
            vec![Change::PermRemoved {
                name: "i_client_talk_power".into(),
                entry: entry("i_client_talk_power", 10),
            }],
        )];
        assert_blocked(&plan_err(&d, &current, &guard), "G2");

        // AddGroupMember (Changed MemberAdded).
        let mut d = empty_diff();
        d.server_groups = vec![changed(
            "Server Admin",
            vec![Change::MemberAdded {
                cldbid: 2,
                nickname: "X".into(),
            }],
        )];
        assert_blocked(&plan_err(&d, &current, &guard), "G2");

        // RemoveGroupMember (Changed MemberRemoved).
        let mut d = empty_diff();
        d.server_groups = vec![changed(
            "Server Admin",
            vec![Change::MemberRemoved {
                cldbid: 2,
                nickname: "X".into(),
            }],
        )];
        assert_blocked(&plan_err(&d, &current, &guard), "G2");

        // DeleteGroup (Removed; el miembro se quita antes y también bloquea).
        let mut d = empty_diff();
        d.server_groups = vec![removed(
            "Server Admin",
            gdata(Vec::new(), vec![member(2, "X")]),
        )];
        assert_blocked(&plan_err(&d, &current, &guard), "G2");

        // Regresión: las MISMAS ops sobre un grupo NO protegido pasan.
        let mut d = empty_diff();
        d.server_groups = vec![changed(
            "Normal",
            vec![
                Change::PermAdded {
                    name: "i_client_talk_power".into(),
                    entry: entry("i_client_talk_power", 10),
                },
                Change::MemberAdded {
                    cldbid: 2,
                    nickname: "X".into(),
                },
            ],
        )];
        let plan = plan_of(&d, &current, &guard);
        assert!(
            plan.steps
                .iter()
                .any(|s| matches!(&s.op, PlanOp::SetGroupPerms { name, .. } if name == "Normal"))
        );
        assert!(plan.steps.iter().any(
            |s| matches!(&s.op, PlanOp::AddGroupMember { sgid_name, .. } if sgid_name == "Normal")
        ));
    }

    #[test]
    fn g2_copy_rename_and_default_group_keys_blocked() {
        let current = g2_current();
        let guard = g2_guard();

        // CopyGroup DESDE el protegido = clonar su set (escalada) y
        // RenameGroup del protegido: ops que el diff nunca genera; se
        // checan a nivel de paso (ruta de restore/plantillas).
        let raw = RawStep::new(
            PlanOp::CopyGroup {
                kind: GroupKind::Server,
                from: "Server Admin".into(),
                new_name: "[mcp-test] clone".into(),
                type_: None,
            },
            "server group '[mcp-test] clone'".into(),
            vec![("group", "[mcp-test] clone".into())],
        );
        let err =
            check_step(&raw, &current, &guard).expect_err("CopyGroup from protected is blocked");
        assert_blocked(&err, "G2");

        // RenameGroup del protegido.
        let raw = RawStep::new(
            PlanOp::RenameGroup {
                kind: GroupKind::Server,
                name: "Server Admin".into(),
                new_name: "[mcp-test] admin2".into(),
            },
            "server group 'Server Admin'".into(),
            vec![
                ("group", "Server Admin".into()),
                ("group", "[mcp-test] admin2".into()),
            ],
        );
        let err = check_step(&raw, &current, &guard).expect_err("renaming protected is blocked");
        assert_blocked(&err, "G2");

        // Regresión: renombrar el NO protegido pasa.
        let raw = RawStep::new(
            PlanOp::RenameGroup {
                kind: GroupKind::Server,
                name: "Normal".into(),
                new_name: "[mcp-test] normal2".into(),
            },
            "server group 'Normal'".into(),
            vec![("group", "Normal".into())],
        );
        assert!(check_step(&raw, &current, &guard).is_ok());

        // SetServerSetting de la clave de grupo por defecto → id protegido.
        let mut d = empty_diff();
        d.server = vec![SettingChange {
            key: "virtualserver_default_servergroup".into(),
            old: Some("10".into()),
            new: Some("9".into()),
        }];
        assert_blocked(&plan_err(&d, &current, &guard), "G2");

        // Apuntar a un id NO protegido pasa (el servidor aplicará su permiso).
        let mut d = empty_diff();
        d.server = vec![SettingChange {
            key: "virtualserver_default_servergroup".into(),
            old: Some("9".into()),
            new: Some("10".into()),
        }];
        assert!(plan_from_diff_at(&d, &current, &guard, 0).is_ok());
    }

    /// La const compartida con guards.rs (`DEFAULT_GROUP_KEYS`, fuente de
    /// verdad) trae las SEIS grafías: TeaSpeak + TS3 para servidor, canal y
    /// admin de canal. La copia vieja de 4 grafías dejaba pasar las dos del
    /// admin de canal (`…channeladmingroup` / `…channel_admin_group`).
    #[test]
    fn g2_covers_all_six_default_group_key_spellings() {
        let current = g2_current();
        let guard = g2_guard();
        for key in [
            "virtualserver_default_servergroup",
            "virtualserver_default_server_group",
            "virtualserver_default_channelgroup",
            "virtualserver_default_channel_group",
            "virtualserver_default_channeladmingroup",
            "virtualserver_default_channel_admin_group",
        ] {
            let mut d = empty_diff();
            d.server = vec![SettingChange {
                key: key.into(),
                old: Some("10".into()),
                new: Some("9".into()),
            }];
            assert_blocked(&plan_err(&d, &current, &guard), "G2");
        }
    }

    // ---- G3 ----

    #[test]
    fn g3_blocks_editor_client_perms() {
        let mut a = snap();
        a.client_perms = vec![ClientPerms {
            cldbid: 1,
            nickname: "Editor".into(),
            perms: vec![entry("i_client_talk_power", 25)],
        }];
        let guard = GuardConfig {
            editor_cldbid: 1,
            ..GuardConfig::default()
        };

        // Cambiar (Changed) → SetClientPerms → G3.
        let mut b = a.clone();
        b.client_perms[0].perms = vec![entry("i_client_talk_power", 50)];
        let d = diff(&a, &b);
        assert_blocked(&plan_err(&d, &a, &guard), "G3");

        // Quitar (Removed) → RemoveClientPerms → G3.
        let mut b2 = a.clone();
        b2.client_perms.clear();
        let d2 = diff(&a, &b2);
        assert_blocked(&plan_err(&d2, &a, &guard), "G3");

        // Regresión: OTRO cliente sí se planifica.
        let mut b3 = a.clone();
        b3.client_perms.push(ClientPerms {
            cldbid: 5,
            nickname: "Other".into(),
            perms: vec![entry("i_client_talk_power", 10)],
        });
        let d3 = diff(&a, &b3);
        let plan = plan_of(&d3, &a, &guard);
        assert!(
            plan.steps
                .iter()
                .any(|s| matches!(&s.op, PlanOp::SetClientPerms { cldbid, .. } if *cldbid == 5))
        );
    }

    #[test]
    fn g3_blocks_removing_editor_from_its_groups() {
        let mut a = snap();
        a.server_groups = vec![GroupSnapshot {
            members: vec![member(1, "Editor")],
            ..grp(11, "Editors")
        }];
        let guard = GuardConfig {
            editor_cldbid: 1,
            editor_groups: vec![11],
            ..GuardConfig::default()
        };

        // Quitar al editor → G3.
        let mut b = a.clone();
        b.server_groups[0].members.clear();
        let d = diff(&a, &b);
        assert_blocked(&plan_err(&d, &a, &guard), "G3");

        // AÑADIR otro miembro al mismo grupo sí se planifica.
        let mut b2 = a.clone();
        b2.server_groups[0].members.push(member(4, "New"));
        let d2 = diff(&a, &b2);
        let plan = plan_of(&d2, &a, &guard);
        assert!(plan.steps.iter().any(
            |s| matches!(&s.op, PlanOp::AddGroupMember { sgid_name, cldbid, .. }
                if sgid_name == "Editors" && *cldbid == 4)
        ));
    }

    /// G3 (hallazgo de la revisión, espejo del guard vivo): BORRAR uno de
    /// los grupos del EDITOR lo expulsa del grupo y destruye sus críticos.
    #[test]
    fn g3_blocks_deleting_an_editor_group() {
        let mut a = snap();
        a.server_groups = vec![grp(9, "Server Admin"), grp(10, "Normal"), grp(21, "Plain")];
        // Editor en el grupo 10 (NO protegido).
        let guard = GuardConfig {
            editor_cldbid: 1,
            editor_groups: vec![10],
            protected_server_groups: vec![9],
            ..GuardConfig::default()
        };

        // Borrar el grupo del editor → G3.
        let mut b = a.clone();
        b.server_groups.retain(|g| g.id != 10);
        let d = diff(&a, &b);
        let e = plan_err(&d, &a, &guard);
        assert_blocked(&e, "G3");
        let PlanError::Blocked { reason, .. } = e else {
            unreachable!()
        };
        assert!(reason.contains("evicts"), "reason explains: {reason}");

        // Regresión: borrar un grupo NI del editor NI protegido se planifica.
        let mut b2 = a.clone();
        b2.server_groups.retain(|g| g.id != 21);
        let d2 = diff(&a, &b2);
        let plan = plan_of(&d2, &a, &guard);
        assert!(
            plan.steps
                .iter()
                .any(|s| matches!(&s.op, PlanOp::DeleteGroup { name, .. } if name == "Plain"))
        );

        // Si el grupo es AMBAS cosas (protegido Y del editor), el orden
        // G2 → G3 de `check_step` deja el bloqueo en G2.
        let mut b3 = a.clone();
        b3.server_groups.retain(|g| g.id != 9);
        let d3 = diff(&a, &b3);
        let both = GuardConfig {
            editor_groups: vec![9],
            ..guard
        };
        assert_blocked(&plan_err(&d3, &a, &both), "G2");
    }

    /// G3(c) (hallazgo de la revisión, espejo del guard vivo): un crítico
    /// con `negated: true` NIEGA el permiso aunque el valor no baje → el
    /// `SetGroupPerms` resultante bloquea; sin negación (valor igual) pasa.
    #[test]
    fn g3_negated_critical_perm_on_editor_group_blocked() {
        let mut a = snap();
        a.server_groups = vec![GroupSnapshot {
            perms: vec![entry("i_group_modify_power", 75)],
            members: vec![member(1, "Editor")],
            ..grp(12, "VIP")
        }];
        let guard = GuardConfig {
            editor_cldbid: 1,
            editor_groups: vec![12],
            ..GuardConfig::default()
        };

        // PermChanged con new.negated → G3 (la negación niega el permiso
        // aunque el valor no cambie).
        let mut b = a.clone();
        let mut negated = entry("i_group_modify_power", 75);
        negated.negated = true;
        b.server_groups[0].perms[0] = negated;
        let d = diff(&a, &b);
        let e = plan_err(&d, &a, &guard);
        assert_blocked(&e, "G3");
        let PlanError::Blocked { reason, .. } = e else {
            unreachable!()
        };
        assert!(reason.contains("negate"), "reason explains: {reason}");

        // PermAdded negado sobre crítico → G3.
        let mut a2 = a.clone();
        a2.server_groups[0].perms.clear();
        let mut b2 = a2.clone();
        let mut negated_add = entry("i_group_member_add_power", 50);
        negated_add.negated = true;
        b2.server_groups[0].perms.push(negated_add);
        let d2 = diff(&a2, &b2);
        assert_blocked(&plan_err(&d2, &a2, &guard), "G3");

        // Regresión: el MISMO valor sin negación se planifica (no baja).
        let mut b3 = a.clone();
        b3.server_groups[0].perms[0] = entry("i_group_modify_power", 75);
        let d3 = diff(&a, &b3);
        assert!(plan_from_diff_at(&d3, &a, &guard, 0).is_ok());

        // Y negar un NO crítico se planifica.
        let mut b4 = a.clone();
        let mut negated_plain = entry("i_client_talk_power", 75);
        negated_plain.negated = true;
        b4.server_groups[0].perms.push(negated_plain);
        let d4 = diff(&a, &b4);
        let plan = plan_of(&d4, &a, &guard);
        assert!(
            plan.steps.iter().any(|s| matches!(&s.op,
                PlanOp::SetGroupPerms { name, perms, .. }
                if name == "VIP" && perms.iter().any(|p| p.negated))),
            "{}",
            plan.render()
        );
    }

    #[test]
    fn g3_critical_perms_on_editor_group_lower_remove_blocked_raise_ok() {
        let mut a = snap();
        a.server_groups = vec![GroupSnapshot {
            perms: vec![
                entry("i_group_modify_power", 75), // crítico
                entry("i_client_talk_power", 75),  // NO crítico
            ],
            members: vec![member(1, "Editor")],
            ..grp(12, "VIP")
        }];
        let guard = GuardConfig {
            editor_cldbid: 1,
            editor_groups: vec![12],
            ..GuardConfig::default()
        };

        // BAJAR un crítico (75 → 10) → G3, con razón que lo explica.
        let mut b = a.clone();
        b.server_groups[0].perms[0] = entry("i_group_modify_power", 10);
        let d = diff(&a, &b);
        let e = plan_err(&d, &a, &guard);
        assert_blocked(&e, "G3");
        let PlanError::Blocked { reason, .. } = e else {
            unreachable!()
        };
        assert!(reason.contains("lower"), "reason explains: {reason}");

        // SUBIR (75 → 80) → ok.
        let mut b2 = a.clone();
        b2.server_groups[0].perms[0] = entry("i_group_modify_power", 80);
        let d2 = diff(&a, &b2);
        let plan2 = plan_of(&d2, &a, &guard);
        assert!(
            plan2
                .steps
                .iter()
                .any(|s| matches!(&s.op, PlanOp::SetGroupPerms { name, .. } if name == "VIP"))
        );

        // QUITAR el crítico → G3.
        let mut b3 = a.clone();
        b3.server_groups[0].perms.remove(0);
        let d3 = diff(&a, &b3);
        assert_blocked(&plan_err(&d3, &a, &guard), "G3");

        // Bajar un NO crítico → ok.
        let mut b4 = a.clone();
        b4.server_groups[0].perms[1] = entry("i_client_talk_power", 10);
        let d4 = diff(&a, &b4);
        let plan4 = plan_of(&d4, &a, &guard);
        assert!(
            plan4
                .steps
                .iter()
                .any(|s| matches!(&s.op, PlanOp::SetGroupPerms { name, .. } if name == "VIP"))
        );

        // Regresión: el MISMO crítico en un grupo NO del editor → ok.
        let mut a5 = snap();
        a5.server_groups = vec![GroupSnapshot {
            perms: vec![entry("i_group_modify_power", 75)],
            ..grp(13, "Others")
        }];
        let mut b5 = a5.clone();
        b5.server_groups[0].perms[0] = entry("i_group_modify_power", 10);
        let d5 = diff(&a5, &b5);
        let plan5 = plan_of(&d5, &a5, &guard);
        assert!(
            plan5
                .steps
                .iter()
                .any(|s| matches!(&s.op, PlanOp::SetGroupPerms { name, .. } if name == "Others"))
        );
    }

    #[test]
    fn g3_security_level_above_identity_blocked() {
        let mut a = snap();
        a.server
            .properties
            .insert(SECURITY_LEVEL_KEY.to_owned(), "10".into());
        let guard = GuardConfig {
            identity_security_level: 10,
            ..GuardConfig::default()
        };

        // 25 > 10 → G3.
        let mut b = a.clone();
        b.server
            .properties
            .insert(SECURITY_LEVEL_KEY.to_owned(), "25".into());
        let d = diff(&a, &b);
        let e = plan_err(&d, &a, &guard);
        assert_blocked(&e, "G3");
        let PlanError::Blocked { reason, .. } = e else {
            unreachable!()
        };
        assert!(
            reason.contains("25") && reason.contains("security level"),
            "{reason}"
        );

        // Bajar (8) → ok.
        let mut b3 = a.clone();
        b3.server
            .properties
            .insert(SECURITY_LEVEL_KEY.to_owned(), "8".into());
        let d3 = diff(&a, &b3);
        let plan3 = plan_of(&d3, &a, &guard);
        assert!(
            plan3
                .steps
                .iter()
                .any(|s| matches!(&s.op, PlanOp::SetServerSetting { value, .. } if value == "8"))
        );
    }

    // ---- G5 ----

    #[test]
    fn g5_blocks_unprefixed_entities_and_server_settings() {
        let mut a = snap();
        a.channels = vec![chan(1, None, "Lobby")];
        let guard = GuardConfig {
            test_mode: true,
            ..GuardConfig::default()
        };

        // Canal SIN prefijo → G5.
        let mut b = a.clone();
        b.channels.push(chan(2, Some(1), "Plain"));
        let d = diff(&a, &b);
        let e = plan_err(&d, &a, &guard);
        assert_blocked(&e, "G5");
        let PlanError::Blocked { reason, .. } = e else {
            unreachable!()
        };
        assert!(
            reason.contains("Plain") && reason.contains("[mcp-test]"),
            "{reason}"
        );

        // Grupo SIN prefijo → G5.
        let mut d2 = empty_diff();
        d2.server_groups = vec![added("Plain group", gdata(Vec::new(), Vec::new()))];
        assert_blocked(&plan_err(&d2, &a, &guard), "G5");

        // SetServerSetting → SIEMPRE G5 en modo test (aunque el valor sea inofensivo).
        let mut d3 = empty_diff();
        d3.server = vec![SettingChange {
            key: "virtualserver_name".into(),
            old: Some("Test".into()),
            new: Some("[mcp-test] Test".into()),
        }];
        assert_blocked(&plan_err(&d3, &a, &guard), "G5");
    }

    #[test]
    fn g5_prefixed_entities_pass() {
        let mut a = snap();
        a.channels = vec![chan(1, None, "Lobby")];
        let guard = GuardConfig {
            test_mode: true,
            ..GuardConfig::default()
        };
        let mut b = a.clone();
        b.channels.push(chan(2, Some(1), "[mcp-test] Plain"));
        b.server_groups = vec![GroupSnapshot {
            members: vec![member(2, "[mcp-test] Bob")],
            ..grp(30, "[mcp-test] VIP")
        }];
        let d = diff(&a, &b);
        let plan = plan_of(&d, &a, &guard);
        assert!(plan.warnings.is_empty());
        assert!(
            plan.steps
                .iter()
                .any(|s| matches!(&s.op, PlanOp::CreateChannel { path, .. } if path == "Lobby/[mcp-test] Plain"))
        );
        assert!(plan.steps.iter().any(
            |s| matches!(&s.op, PlanOp::CreateGroup { name, .. } if name == "[mcp-test] VIP")
        ));
        assert!(
            plan.steps
                .iter()
                .any(|s| matches!(&s.op, PlanOp::AddGroupMember { nickname, .. } if nickname == "[mcp-test] Bob"))
        );
    }

    // ---- Clasificación destructive, summary y render ----

    #[test]
    fn destructive_flags_summary_and_render_match() {
        // rename plan: 1 create (safe) + 1 delete (destructive).
        let mut a = snap();
        a.channels = vec![chan(1, None, "Lobby"), chan(2, Some(1), "Old")];
        let mut b = snap();
        b.channels = vec![chan(1, None, "Lobby"), chan(2, Some(1), "New")];
        let d = diff(&a, &b);
        let plan = plan_of(&d, &a, &base_guard());

        assert_eq!(plan.steps.iter().filter(|s| s.destructive).count(), 1);
        assert!(
            matches!(&plan.steps[0].op, PlanOp::CreateChannel { .. }) && !plan.steps[0].destructive
        );
        assert!(
            matches!(plan.steps[1].op, PlanOp::DeleteChannel { .. }) && plan.steps[1].destructive
        );

        let summary = plan.summary();
        assert!(
            summary.contains("2 steps (1 safe, 1 destructive)"),
            "summary: {summary}"
        );
        assert!(summary.contains("create_channel=1"));
        assert!(summary.contains("delete_channel=1"));
        assert!(summary.contains("warnings=1"));

        let rendered = plan.render();
        assert!(
            rendered.contains("#0 [safe] create_channel"),
            "render: {rendered}"
        );
        assert!(
            rendered.contains("#1 [destructive] delete_channel"),
            "render: {rendered}"
        );
        assert!(rendered.contains("warning: "), "render: {rendered}");

        // Clasificación por variante (ops que el diff no genera incluidos).
        assert!(destructive(&PlanOp::SetServerSetting {
            key: "k".into(),
            value: "v".into()
        }));
        assert!(destructive(&PlanOp::RemoveGroupMember {
            sgid_name: "g".into(),
            cldbid: 1,
            nickname: "n".into()
        }));
        assert!(!destructive(&PlanOp::MoveChannel {
            path: "p".into(),
            new_parent_path: None,
            order: None
        }));
        assert!(!destructive(&PlanOp::AddGroupMember {
            sgid_name: "g".into(),
            cldbid: 1,
            nickname: "n".into()
        }));
    }

    // ---- Hash y huella ----

    #[test]
    fn plan_hash_is_deterministic_and_step_sensitive() {
        let mut a = snap();
        a.channels = vec![chan(1, None, "Lobby")];
        let mk = |value: i64| {
            let mut d = empty_diff();
            d.server_groups = vec![added(
                "[mcp-test] VIP",
                gdata(vec![entry("i_client_talk_power", value)], Vec::new()),
            )];
            d
        };
        let d = mk(10);
        let p1 = plan_of(&d, &a, &base_guard());
        let p2 = plan_of(&d, &a, &base_guard());
        assert_eq!(p1.plan_hash, p2.plan_hash, "same diff → same hash");
        assert_eq!(p1.plan_id, p2.plan_id);
        assert_eq!(p1.plan_id.len(), 8, "plan_id = 8 hex chars");
        assert_eq!(p1.plan_hash.len(), 64, "sha256 = 64 hex chars");

        // created_at NO participa en el hash.
        let p3 = plan_from_diff_at(&d, &a, &base_guard(), 999).expect("plan");
        assert_eq!(p1.plan_hash, p3.plan_hash);
        assert_ne!(p1.created_at, p3.created_at);

        // Cualquier cambio de paso → otro hash.
        let p4 = plan_of(&mk(20), &a, &base_guard());
        assert_ne!(p1.plan_hash, p4.plan_hash);
    }

    #[test]
    fn state_fingerprint_is_canonical_and_sensitive() {
        let mut s1 = snap();
        s1.channels = vec![
            chan_with_perms(2, Some(1), "Kid", vec![entry("i_client_talk_power", 10)]),
            chan(1, None, "Lobby"),
        ];
        s1.server_groups = vec![GroupSnapshot {
            members: vec![member(2, "Alicia")],
            ..grp(10, "Members")
        }];

        // Idénticos → iguales.
        let s2 = s1.clone();
        assert_eq!(
            ChangePlan::state_fingerprint(&s1),
            ChangePlan::state_fingerprint(&s2)
        );

        // CANÓNICO: reordenar canales → MISMA huella.
        let mut s3 = s1.clone();
        s3.channels.reverse();
        assert_eq!(
            ChangePlan::state_fingerprint(&s1),
            ChangePlan::state_fingerprint(&s3)
        );

        // Cambiar el VALOR de un permiso (mismo conteo) → otra huella.
        let mut s4 = s1.clone();
        s4.channels[0].perms[0] = entry("i_client_talk_power", 99);
        assert_ne!(
            ChangePlan::state_fingerprint(&s1),
            ChangePlan::state_fingerprint(&s4)
        );

        // Añadir un permiso → otra huella.
        let mut s5 = s1.clone();
        s5.channels[0]
            .perms
            .push(entry("i_channel_needed_talk_power", 5));
        assert_ne!(
            ChangePlan::state_fingerprint(&s1),
            ChangePlan::state_fingerprint(&s5)
        );

        // Cambiar un miembro → otra huella.
        let mut s6 = s1.clone();
        s6.server_groups[0].members.push(member(4, "New"));
        assert_ne!(
            ChangePlan::state_fingerprint(&s1),
            ChangePlan::state_fingerprint(&s6)
        );
    }

    // ---- D6: ids de permiso descartados ----

    #[test]
    fn perm_ids_are_stripped_from_planned_perms() {
        let mut d = empty_diff();
        d.channels = vec![changed(
            "Lobby",
            vec![Change::PermAdded {
                name: "b_video_screen".into(),
                entry: entry_id("b_video_screen", 1, 77),
            }],
        )];
        let plan = plan_of(&d, &snap(), &base_guard());
        let Some(PlanStep {
            op: PlanOp::SetChannelPerms { perms, .. },
            ..
        }) = plan.steps.first()
        else {
            panic!("expected SetChannelPerms, got {:?}", plan.steps);
        };
        assert_eq!(perms.len(), 1);
        assert_eq!(perms[0].id, None, "D6: the informative id is dropped");
        assert_eq!(perms[0].name, "b_video_screen");
    }

    // ---- Diff vacío ----

    #[test]
    fn empty_diff_plans_nothing() {
        let plan = plan_of(&empty_diff(), &snap(), &base_guard());
        assert!(plan.steps.is_empty());
        assert!(plan.warnings.is_empty());
        assert_eq!(plan.plan_id.len(), 8);
        assert_eq!(
            plan.summary(),
            format!("plan {}: 0 steps (0 safe, 0 destructive)", plan.plan_id)
        );
        assert_eq!(plan.render(), "");
    }

    // ---- Escenario completo de restore ----

    #[test]
    fn full_restore_scenario_applies_desired_onto_current() {
        // A = servidor vivo; B = deseado (A + grupo/canal/permiso/miembro/ajuste extra).
        let mut a = snap();
        a.channels = vec![chan_default(1, None, "Lobby"), chan(2, Some(1), "Games")];
        a.server_groups = vec![
            grp(9, "Server Admin"),
            GroupSnapshot {
                members: vec![member(2, "Alicia")],
                ..grp(10, "Members")
            },
        ];
        a.channel_groups = vec![grp(21, "Host")];

        let mut b = a.clone();
        b.server.name = "Renamed".into();
        b.channels.push(chan_with_perms(
            3,
            Some(2),
            "Shooter",
            vec![entry("i_channel_needed_talk_power", 10)],
        ));
        b.server_groups.push(GroupSnapshot {
            perms: vec![entry_b("b_video_screen", true)],
            members: vec![member(3, "Bob")],
            ..grp(30, "[mcp-test] VIP")
        });
        b.server_groups[1].perms = vec![entry("i_client_talk_power", 25)];
        b.channel_groups.push(grp(22, "[mcp-test] VIPHost"));
        b.assignments = vec![ChannelGroupAssignment {
            cid: 3,
            cgid: 21,
            cldbid: 2,
        }];
        b.client_perms = vec![ClientPerms {
            cldbid: 2,
            nickname: "Alicia".into(),
            perms: vec![entry_b("b_video_screen", true)],
        }];

        let d = diff(&a, &b);
        assert!(!d.is_empty());
        let plan = plan_of(&d, &a, &base_guard());
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);

        let steps: Vec<&PlanOp> = plan.steps.iter().map(|s| &s.op).collect();

        // 1) crear grupos (servidor, luego canal).
        assert!(matches!(
            steps[0],
            PlanOp::CreateGroup { kind: GroupKind::Server, name, .. } if name == "[mcp-test] VIP"
        ));
        assert!(matches!(
            steps[1],
            PlanOp::CreateGroup { kind: GroupKind::Channel, name, .. } if name == "[mcp-test] VIPHost"
        ));
        // 2) permisos de grupo: el set COMPLETO del nuevo + el cambio de Members.
        assert!(matches!(
            steps[2],
            PlanOp::SetGroupPerms { kind: GroupKind::Server, name, perms }
            if name == "[mcp-test] VIP" && perms.len() == 1 && perms[0].name == "b_video_screen"
        ));
        assert!(matches!(
            steps[3],
            PlanOp::SetGroupPerms { kind: GroupKind::Server, name, perms }
            if name == "Members" && perms.len() == 1 && perms[0].name == "i_client_talk_power"
        ));
        // 3) crear canales (el padre "Games" ya existe en current)…
        let create_shooter = idx(&plan, |op| {
            matches!(op, PlanOp::CreateChannel { path, parent_path, name, .. }
                if path == "Lobby/Games/Shooter" && parent_path.as_deref() == Some("Lobby/Games") && name == "Shooter")
        });
        assert!(create_shooter > 3, "channel creates after group perms");
        // 4) permisos del canal NUEVO justo tras crearlo, y permisos de cliente.
        assert!(matches!(
            steps[create_shooter + 1],
            PlanOp::SetChannelPerms { path, perms }
            if path == "Lobby/Games/Shooter" && perms.len() == 1 && perms[0].name == "i_channel_needed_talk_power"
        ));
        assert!(steps.iter().any(|op| matches!(
            op,
            PlanOp::SetClientPerms { cldbid, perms }
            if *cldbid == 2 && perms.len() == 1 && perms[0].name == "b_video_screen"
        )));
        // 5) miembros y asignaciones.
        assert!(steps.iter().any(|op| matches!(
            op,
            PlanOp::AddGroupMember { sgid_name, cldbid, nickname }
            if sgid_name == "[mcp-test] VIP" && *cldbid == 3 && nickname == "Bob"
        )));
        assert!(steps.iter().any(|op| matches!(
            op,
            PlanOp::AssignChannelGroup { path, cgid_name, cldbid }
            if path == "Lobby/Games/Shooter" && cgid_name == "Host" && *cldbid == 2
        )));
        // 6) ajustes del servidor.
        assert!(steps.iter().any(|op| matches!(
            op,
            PlanOp::SetServerSetting { key, value } if key == "virtualserver_name" && value == "Renamed"
        )));
        // B es un superconjunto: sólo hay pasos safe… salvo SetServerSetting,
        // que la clasificación marca SIEMPRE destructive (ajuste de nivel
        // servidor) aunque el cambio sea aditivo.
        assert!(
            plan.steps
                .iter()
                .all(|s| !s.destructive || matches!(s.op, PlanOp::SetServerSetting { .. })),
            "restore-add only"
        );
        // ids consecutivos y hash reproducible.
        for (i, s) in plan.steps.iter().enumerate() {
            assert_eq!(s.id, i);
        }
        let again = plan_of(&d, &a, &base_guard());
        assert_eq!(plan.plan_hash, again.plan_hash);
    }

    // ---- Warnings de campos no expresables ----

    #[test]
    fn unexpressible_changes_warn_instead_of_stepping() {
        // Limpiar el topic (Some → None) no es expresable → warning, sin paso.
        let mut a = snap();
        let mut with_topic = chan(1, None, "Lobby");
        with_topic.props.topic = Some("t".into());
        a.channels = vec![with_topic];
        let mut b = snap();
        b.channels = vec![chan(1, None, "Lobby")];
        let d = diff(&a, &b);
        let plan = plan_of(&d, &a, &base_guard());
        assert!(
            plan.steps
                .iter()
                .all(|s| !matches!(&s.op, PlanOp::EditChannel { .. })),
            "no EditChannel for a cleared field"
        );
        assert_eq!(plan.warnings.len(), 1);
        assert!(plan.warnings[0].contains("topic"), "{:?}", plan.warnings[0]);
    }

    // ---- Padre ausente en los creates ----

    #[test]
    fn missing_parent_warns_but_still_plans() {
        let mut d = empty_diff();
        d.channels = vec![added("Ghost/Kid", cdata("Kid", Some("Ghost")))];
        let plan = plan_of(&d, &snap(), &base_guard());
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(plan.warnings.len(), 1);
        assert!(plan.warnings[0].contains("Ghost"), "{:?}", plan.warnings[0]);
        match &plan.steps[0].op {
            PlanOp::CreateChannel {
                path, parent_path, ..
            } => {
                assert_eq!(path, "Ghost/Kid");
                assert_eq!(parent_path.as_deref(), Some("Ghost"));
            }
            other => panic!("{other:?}"),
        }
    }
}
