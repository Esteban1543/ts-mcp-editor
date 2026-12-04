//! Executor (tarea 3.4 del plan): aplica un [`ChangePlan`] a través de los
//! guards, resolviendo los ids EN TIEMPO DE EJECUCIÓN.
//!
//! # Arquitectura (plan §4)
//!
//! El [`Executor`] recibe DOS vistas del MISMO servidor:
//!
//! * `inner` ([`Arc<T>`] crudo): SOLO para el pre-snapshot automático
//!   (lecturas de [`crate::snapshot::capture`]); jamás escribe.
//! * `admin` ([`Arc<GuardedApi<T>>`]): TODA lectura de resolución y TODA
//!   escritura pasa por aquí — G1–G5 son la enforcement real. El planner
//!   ya rechazó temprano a nivel de plan, pero el executor sobrevive a
//!   planes hechos a mano (un `Blocked` de guard detiene la run igual).
//!
//! # Traducción de ids en runtime (el núcleo)
//!
//! El plan referencia entidades por claves ESTABLES (ruta de canal,
//! nombre de grupo) porque los ids numéricos son inestables al recrear.
//! El executor mantiene un contexto de resolución por run que combina:
//!
//! 1. los ids NUEVOS creados en ESTA run (`CreateChannel` → cid devuelto,
//!    registrado ruta→cid; `CreateGroup`/`CopyGroup` → id devuelto,
//!    nombre→id) — consultados SIEMPRE primero;
//! 2. lookups VIVOS vía lecturas de `admin` (`resolve::resolve_channel`
//!    camina la ruta por niveles; `resolve::resolve_group` busca el nombre
//!    exacto; el `cldbid` va directo: es estable).
//!
//! Un paso cuya entidad no se puede resolver (ni en esta run ni en el
//! servidor) detiene la run con un error `Inconsistent` que NOMBRA la
//! entidad: la IA puede re-planificar contra estado fresco con ese
//! mensaje. Los renames/borrados actualizan el contexto (el nombre viejo
//! deja de resolver; el borrado se olvida).
//!
//! Caso especial [`PlanOp::MoveChannel`]: el planner emite el path DESTINO
//! (`path = new_path` de cada `Change::ChannelMoved`), así que el canal
//! movido puede estar aún viviendo en su ruta vieja. La resolución es:
//! mapa de esta run → ruta viva → NOMBRE HOJA único en el árbol (ver
//! [`Executor::moved_cid`]). El `order` del paso es el cid del hermano
//! precedente EN EL ESTADO QUE SE DIFEÓ: se revalida contra el árbol
//! ACTUAL y, si ya no es un hermano vivo bajo el mismo padre, se OMITE el
//! argumento dejando un warning en [`ApplyReport::warnings`] — la
//! posición es cosmética y NUNCA aborta una run (regresión del restore
//! de la Fase 7: `channelmove order=<cid rancio>` → `error id=768`).
//!
//! # Parada en el primer error
//!
//! Los pasos corren EN ORDEN (el planner garantiza orden válido). El
//! primer error —de resolución, del servidor o de un guard
//! (`TsError::Blocked`)— detiene la run: lo ya ejecutado va en
//! [`ApplyReport::applied`], el paso que falló en [`ApplyReport::failed`]
//! y los NUNCA intentados en [`ApplyReport::pending`] (por id). El
//! resultado es `Ok(ApplyReport)` con `failed: Some`: la run terminó
//! PARCIALMENTE y eso no es un error del executor. `Err` queda reservado
//! para fallos de captura/escritura del pre-snapshot y errores de
//! infraestructura.
//!
//! # Pre-snapshot automático
//!
//! Con `snapshot_path: Some(_)`, [`Executor::apply`] captura el estado
//! ANTES de ejecutar nada (`snapshot::capture` sobre `inner`) y lo
//! escribe ATÓMICAMENTE (fichero tmp + rename) en la ruta pedida.
//! Cualquier fallo de captura o escritura ⇒ `Err`: NUNCA se aplica un
//! plan sin su backup. La serialización del JSON es del schema v1 de
//! 3.1 ([`Snapshot::to_json`]); el `captured_at` del reloj no participa
//! en nada de la ejecución.
//!
//! Fase 5 §A: el pre-snapshot del camino GENÉRICO ([`Executor::apply`],
//! el que usan los planes multi-paso de `tools/changes.rs`) es SIEMPRE
//! COMPLETO — esos planes necesitan todo el estado y NO se ven afectados
//! por `BOT_EDICION_PRESNAPSHOT=minimal` (el flag sólo recorta las ops
//! SIMPLES destructivas de la capa bot-edicion; tampoco aplica a
//! `snapshot_create`).
//!
//! v2 T1: [`Executor::apply_scoped`] acepta el objetivo PARCIAL de un
//! restore (`partial_scope`): su pre-snapshot es la REBANADA actual de ese
//! objetivo ([`snapshot::capture_restore_slice`], 1-4 comandos) — el «undo
//! del undo» sólo necesita esa rebanada. `None` = full (histórico).
//!
//! # Dry-run
//!
//! [`Executor::dry_run`] resuelve las entidades de CADA paso contra el
//! estado actual SIN escribir: reporta qué pasos se aplicarían, cuál
//! fallaría por resolución y cuáles quedarían pendientes. Los guards NO
//! se consultan aquí (resolución pura: el bloqueo por guard se verá en
//! `apply`). Los pasos de creación aún no tienen entidad: se marcan
//! [`AppliedStep::will_create`] y registran su clave en el contexto para
//! que los pasos posteriores DEL MISMO plan resuelvan contra ellos.
//!
//! # Auditoría (la Fase 5 la cablea)
//!
//! El executor NO escribe el log de auditoría (tarea 3.6): [`AppliedStep`]
//! y [`FailedStep`] llevan (op + entidad + ids creados + error) suficientes
//! para serializarlo. Todo [`ApplyReport`] es `Serialize`/`Deserialize`.
//!
//! Nota: la revalidación de `ChangePlan::state_fingerprint` antes de
//! aplicar es de la tarea 3.5 (confirmación), que recibe la huella junto
//! al token; el executor de 3.4 no la recibe.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::api::{ApiError, ServerApi};
use crate::catalog::Catalog;
use crate::guards::GuardedApi;
use crate::model::{Channel, GroupKind, PermTarget};
use crate::planner::{ChangePlan, PlanOp, PlanStep};
use crate::resolve::{ChannelRef, GroupRef, ResolveError, resolve_channel, resolve_group};
use crate::snapshot::{Snapshot, SnapshotSource, capture, capture_restore_slice};

// -------------------------------------------------------- reporte ----

/// Id NUEVO creado por un paso (`CreateChannel`/`CreateGroup`/`CopyGroup`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CreatedId {
    /// Clase de entidad: `channel`, `server group`, `channel group`.
    pub what: String,
    /// Clave estable con la que el plan la referencia (ruta o nombre).
    pub name: String,
    /// Id numérico devuelto por el servidor (cid/sgid/cgid).
    pub id: u32,
}

/// Paso aplicado con éxito (o resuelto, en dry-run).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AppliedStep {
    /// Id del paso dentro del plan.
    pub id: usize,
    /// Nombre corto del op (`create_channel`, …); el mismo vocabulario de
    /// `ChangePlan::render` (auditoría 3.6 / salida de las tools 5.x).
    pub op: String,
    /// Clave humana del paso, tal cual vino en [`PlanStep::entity`].
    pub entity: String,
    /// `true` SOLO en [`Executor::dry_run`] para ops de creación: la
    /// entidad aún no existe y no hay ids reales.
    pub will_create: bool,
    /// Ids nuevos que el paso registró (vacío salvo creaciones). Con ellos
    /// la auditoría puede trazar «este plan creó el cid X».
    pub created_ids: Vec<CreatedId>,
}

/// Paso que DETUVO la run (resolución imposible, error del servidor o
/// bloqueo de un guard).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FailedStep {
    /// Id del paso que falló.
    pub id: usize,
    /// Nombre corto del op.
    pub op: String,
    /// Clave humana del paso.
    pub entity: String,
    /// El `ApiError` que detuvo la run, renderizado (Display): conserva el
    /// id crudo del cable y, si fue un guard, la regla (`blocked by guard
    /// G2: …`). Va como String para que la Fase 5 serialice el reporte.
    pub error: String,
}

/// Resultado de aplicar (o simular) un plan. La Fase 5 lo serializa tal
/// cual en la salida de `plan_apply`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ApplyReport {
    /// Id del plan aplicado ([`ChangePlan::plan_id`]).
    pub plan_id: String,
    /// Pasos ejecutados EN ORDEN (resueltos, en dry-run).
    pub applied: Vec<AppliedStep>,
    /// El paso que detuvo la run; `None` si TODO se aplicó.
    pub failed: Option<FailedStep>,
    /// Ids de los pasos NUNCA intentados (los que siguen al que falló).
    pub pending: Vec<usize>,
    /// Avisos NO letales recogidos durante la run: pasos que se ejecutaron
    /// de forma BEST-EFFORT en vez de abortar (p. ej. un `move_channel`
    /// cuyo `order` referenciaba un cid rancio se aplicó SIN posición
    /// explícita). Vacío cuando todo salió exactamente como el plan.
    /// `#[serde(default)]`: campo ADITIVO — reportes serializados antes de
    /// él siguen deserializando y los consumidores no cambian.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Ruta del pre-snapshot automático (solo `apply` con `snapshot_path`).
    pub pre_snapshot: Option<PathBuf>,
}

// ------------------------------------------------------- executor ----

/// Aplica [`ChangePlan`]s escribiendo SIEMPRE a través de
/// [`GuardedApi`] (D11: los guards no se pueden saltar; el executor no
/// usa `into_inner`).
pub struct Executor<T: SnapshotSource> {
    /// Vista cruda del servidor: SOLO para capturar el pre-snapshot.
    inner: Arc<T>,
    /// TODA escritura (y las lecturas de resolución) pasan por los guards.
    admin: Arc<GuardedApi<T>>,
}

impl<T: SnapshotSource> Executor<T> {
    /// Compone el executor sobre el mismo servidor con dos vistas: `inner`
    /// para el snapshot (lecturas crudas) y `admin` para todo lo demás.
    pub fn new(inner: Arc<T>, admin: Arc<GuardedApi<T>>) -> Self {
        Self { inner, admin }
    }

    /// Aplica el plan paso a paso. Con `snapshot_path: Some(_)`, captura y
    /// escribe el pre-snapshot ANTES de ejecutar nada; si la captura o la
    /// escritura falla devuelve `Err` y el plan NO se toca. Un fallo en un
    /// paso NO es `Err`: devuelve `Ok(ApplyReport)` con `failed: Some`
    /// (ver «parada en el primer error» en la cabecera del módulo).
    ///
    /// Delega en [`Executor::apply_scoped`] con `partial_scope: None`:
    /// pre-snapshot COMPLETO (histórico — el camino de `tools/changes.rs`
    /// con `PendingOp::Plan` sigue entrando por aquí).
    pub async fn apply(
        &self,
        plan: &ChangePlan,
        snapshot_path: Option<&Path>,
    ) -> Result<ApplyReport, ApiError> {
        self.apply_scoped(plan, snapshot_path, None).await
    }

    /// EN: apply with a SCOPED pre-snapshot (performance plan v2, T1).
    /// `partial_scope: None` = the WHOLE server ([`capture`], the historical
    /// behavior — identical to [`Executor::apply`]). `Some(partial)` = the
    /// PARTIAL target of a restore: the pre-snapshot captures ONLY the
    /// current state of the slice that target references
    /// ([`capture_restore_slice`]) — the "undo of the undo" needs just that
    /// slice (a full capture here was the second ~470-command bottleneck
    /// that made a partial restore cost ~234 s). A snapshot that is NOT
    /// partial is API misuse: fail-safe to the full capture with a note in
    /// the log. Everything else (guards, step order, stop-on-first-error)
    /// is EXACTLY [`Executor::apply`].
    /// ES: aplica con un pre-snapshot DE REBANADA (plan de rendimiento v2,
    /// T1). `partial_scope: None` = el servidor ENTERO ([`capture`], el
    /// comportamiento histórico — idéntico a [`Executor::apply`]).
    /// `Some(partial)` = el objetivo PARCIAL de un restore: el pre-snapshot
    /// captura SOLO el estado actual de la rebanada que ese objetivo
    /// referencia ([`capture_restore_slice`]) — el «undo del undo» sólo
    /// necesita esa rebanada (la captura completa aquí era el SEGUNDO
    /// cuello de botella de ~470 comandos que hacía costar ~234 s el
    /// restore de un parcial). Un snapshot que NO sea parcial es MISUSE de
    /// la API: fail-safe a la captura completa con nota en el log. TODO lo
    /// demás (guards, orden de pasos, parada en el primer error) es
    /// EXACTAMENTE [`Executor::apply`].
    pub async fn apply_scoped(
        &self,
        plan: &ChangePlan,
        snapshot_path: Option<&Path>,
        partial_scope: Option<&Snapshot>,
    ) -> Result<ApplyReport, ApiError> {
        let pre_snapshot = match snapshot_path {
            Some(path) => Some(self.write_pre_snapshot(path, partial_scope).await?),
            None => None,
        };
        self.run(plan, true, pre_snapshot).await
    }

    /// Dry-run: resuelve las entidades de cada paso contra el estado actual
    /// SIN escribir nada (lecturas de resolución solamente; los guards no se
    /// consultan). `applied` trae los pasos que SE APLICARÍAN — los creates
    /// marcados [`AppliedStep::will_create`]—; `failed` el primero cuya
    /// entidad no se puede resolver; `pending` los nunca evaluados.
    pub async fn dry_run(&self, plan: &ChangePlan) -> Result<ApplyReport, ApiError> {
        self.run(plan, false, None).await
    }

    /// Motor común de `apply`/`dry_run`: mismas resoluciones y mismo orden;
    /// `write == false` ejecuta SOLO la parte de resolución.
    async fn run(
        &self,
        plan: &ChangePlan,
        write: bool,
        pre_snapshot: Option<PathBuf>,
    ) -> Result<ApplyReport, ApiError> {
        let mut report = ApplyReport {
            plan_id: plan.plan_id.clone(),
            applied: Vec::with_capacity(plan.steps.len()),
            failed: None,
            pending: Vec::new(),
            warnings: Vec::new(),
            pre_snapshot,
        };
        let mut ctx = RunContext::default();
        for (index, step) in plan.steps.iter().enumerate() {
            let op = op_name(&step.op);
            let executed = self
                .exec_step(step, &mut ctx, write, &mut report.warnings)
                .await;
            match executed {
                Ok(created_ids) => report.applied.push(AppliedStep {
                    id: step.id,
                    op: op.to_owned(),
                    entity: step.entity.clone(),
                    will_create: !write && is_create(&step.op),
                    created_ids,
                }),
                Err(error) => {
                    report.failed = Some(FailedStep {
                        id: step.id,
                        op: op.to_owned(),
                        entity: step.entity.clone(),
                        error: error.to_string(),
                    });
                    report.pending = plan.steps[index + 1..].iter().map(|s| s.id).collect();
                    break;
                }
            }
        }
        Ok(report)
    }

    /// Ejecuta (o solo resuelve, con `write == false`) un paso a través de
    /// los guards. Devuelve los ids que el paso CREÓ (vacío en el resto).
    /// `warnings` acumula los avisos NO letales del paso (best-effort): un
    /// paso con warning se considera aplicado y NO detiene la run.
    async fn exec_step(
        &self,
        step: &PlanStep,
        ctx: &mut RunContext,
        write: bool,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<CreatedId>, ApiError> {
        let admin = &*self.admin;
        match &step.op {
            PlanOp::CreateChannel {
                path,
                parent_path,
                name,
                props,
            } => {
                // El padre se resuelve TAMBIÉN en dry-run: un padre ausente
                // es exactamente lo que el dry-run debe destapar.
                let parent = match parent_path {
                    None => None,
                    Some(p) => Some(self.channel_cid(ctx, p).await?),
                };
                if !write {
                    ctx.channel(path, 0); // placeholder: en dry-run no se escribe
                    return Ok(Vec::new());
                }
                let cid = admin.create_channel(name, parent, props).await?;
                ctx.channel(path, cid);
                Ok(vec![CreatedId {
                    what: "channel".to_owned(),
                    name: path.clone(),
                    id: cid,
                }])
            }
            PlanOp::EditChannel { path, props } => {
                let cid = self.channel_cid(ctx, path).await?;
                if write {
                    admin.edit_channel(cid, props).await?;
                }
                Ok(Vec::new())
            }
            PlanOp::MoveChannel {
                path,
                new_parent_path,
                order,
            } => {
                let cid = self.moved_cid(ctx, path).await?;
                // Planner nota 2: `new_parent_path: None` NO es raíz sino «el
                // padre del PROPIO path» (reordenar en el mismo padre, o
                // mover a raíz cuando el path destino está en forma raíz).
                // El padre SIEMPRE se resuelve contra el árbol ACTUAL (la
                // ruta viva o el mapa de esta run), y `None` llega al cable
                // como `cpid=0` (move a raíz).
                let parent = match new_parent_path {
                    Some(p) => Some(self.channel_cid(ctx, p).await?),
                    None => match parent_of(path) {
                        None => None,
                        Some(p) => Some(self.channel_cid(ctx, &p).await?),
                    },
                };
                if !write {
                    ctx.channel(path, cid); // el path destino pasa a resolver
                    return Ok(Vec::new());
                }
                // El `order` del plan es el cid del hermano PRECEDENTE en el
                // estado que se difeó (p. ej. el SNAPSHOT de un restore):
                // caduca cuando los hermanos cambian (otro canal borrado) y
                // el servidor rechaza `channelmove order=<cid rancio>` con
                // `error id=768`. La posición es un cosmético: se REVALIDA
                // contra el árbol ACTUAL y, si el cid no es un hermano vivo
                // bajo el MISMO padre, se OMITE el argumento (el canal
                // queda en su posición por defecto) con un WARNING — jamás
                // aborta la run por una referencia de posición rancia. (En
                // dry-run no se revalida: el padre puede ser un placeholder
                // de esta run y el aviso sería espurio.)
                let order = match order {
                    None => None,
                    Some(order_cid) => {
                        let order_cid = *order_cid;
                        let channels = self.admin.channels().await?;
                        let live_sibling = channels.iter().any(|c| {
                            c.cid as u64 == order_cid && c.cid != cid && c.parent == parent
                        });
                        if live_sibling {
                            Some(order_cid)
                        } else {
                            warnings.push(format!(
                                "step #{} ({} {}): order cid={} is stale (not a live \
                                 sibling under {}); moved without an explicit order — the \
                                 position is best-effort",
                                step.id,
                                op_name(&step.op),
                                step.entity,
                                order_cid,
                                match parent {
                                    Some(p) => format!("parent cid {p}"),
                                    None => "root".to_owned(),
                                },
                            ));
                            None
                        }
                    }
                };
                admin.move_channel(cid, parent, order).await?;
                ctx.channel(path, cid);
                Ok(Vec::new())
            }
            PlanOp::DeleteChannel { path, force } => {
                let cid = self.channel_cid(ctx, path).await?;
                if write {
                    admin.delete_channel(cid, *force).await?;
                    ctx.unchannel(path);
                }
                Ok(Vec::new())
            }
            PlanOp::SetChannelPerms { path, perms } => {
                let cid = self.channel_cid(ctx, path).await?;
                if write {
                    admin
                        .set_permissions(&PermTarget::Channel { cid }, perms)
                        .await?;
                }
                Ok(Vec::new())
            }
            PlanOp::RemoveChannelPerms { path, names } => {
                let cid = self.channel_cid(ctx, path).await?;
                if write {
                    admin
                        .remove_permissions(&PermTarget::Channel { cid }, names)
                        .await?;
                }
                Ok(Vec::new())
            }
            PlanOp::CreateGroup { kind, name, type_ } => {
                if !write {
                    ctx.group(*kind, name, 0); // placeholder de dry-run
                    return Ok(Vec::new());
                }
                let id = admin.create_group(*kind, name, *type_).await?;
                ctx.group(*kind, name, id);
                Ok(vec![CreatedId {
                    what: kind_label(*kind).to_owned(),
                    name: name.clone(),
                    id,
                }])
            }
            PlanOp::RenameGroup {
                kind,
                name,
                new_name,
            } => {
                let id = self.group_id(ctx, *kind, name).await?;
                if write {
                    admin.rename_group(*kind, id, new_name).await?;
                    // El nombre viejo deja de resolver por ctx; el nuevo pasa
                    // a resolver por él (el vivo también lo encontrará, pero
                    // el orden ctx-primero queda consistente).
                    ctx.ungroup(*kind, name);
                    ctx.group(*kind, new_name, id);
                }
                Ok(Vec::new())
            }
            PlanOp::DeleteGroup { kind, name, force } => {
                let id = self.group_id(ctx, *kind, name).await?;
                if write {
                    admin.delete_group(*kind, id, *force).await?;
                    ctx.ungroup(*kind, name);
                }
                Ok(Vec::new())
            }
            PlanOp::CopyGroup {
                kind,
                from,
                new_name,
                type_,
            } => {
                let src = self.group_id(ctx, *kind, from).await?;
                if !write {
                    ctx.group(*kind, new_name, 0);
                    return Ok(Vec::new());
                }
                let id = admin.copy_group(*kind, src, new_name, *type_).await?;
                ctx.group(*kind, new_name, id);
                Ok(vec![CreatedId {
                    what: kind_label(*kind).to_owned(),
                    name: new_name.clone(),
                    id,
                }])
            }
            PlanOp::SetGroupPerms { kind, name, perms } => {
                let id = self.group_id(ctx, *kind, name).await?;
                if write {
                    admin
                        .set_permissions(&group_target(*kind, id), perms)
                        .await?;
                }
                Ok(Vec::new())
            }
            PlanOp::RemoveGroupPerms { kind, name, names } => {
                let id = self.group_id(ctx, *kind, name).await?;
                if write {
                    admin
                        .remove_permissions(&group_target(*kind, id), names)
                        .await?;
                }
                Ok(Vec::new())
            }
            PlanOp::AddGroupMember {
                sgid_name, cldbid, ..
            } => {
                let sgid = self.group_id(ctx, GroupKind::Server, sgid_name).await?;
                if write {
                    admin.set_server_group_member(sgid, *cldbid, true).await?;
                }
                Ok(Vec::new())
            }
            PlanOp::RemoveGroupMember {
                sgid_name, cldbid, ..
            } => {
                let sgid = self.group_id(ctx, GroupKind::Server, sgid_name).await?;
                if write {
                    admin.set_server_group_member(sgid, *cldbid, false).await?;
                }
                Ok(Vec::new())
            }
            PlanOp::AssignChannelGroup {
                path,
                cgid_name,
                cldbid,
            } => {
                let cid = self.channel_cid(ctx, path).await?;
                let cgid = self.group_id(ctx, GroupKind::Channel, cgid_name).await?;
                if write {
                    admin
                        .set_channel_group_of_client(cgid, cid, *cldbid)
                        .await?;
                }
                Ok(Vec::new())
            }
            PlanOp::SetClientPerms { cldbid, perms } => {
                if write {
                    admin
                        .set_permissions(&PermTarget::Client { cldbid: *cldbid }, perms)
                        .await?;
                }
                Ok(Vec::new())
            }
            PlanOp::RemoveClientPerms { cldbid, names } => {
                if write {
                    admin
                        .remove_permissions(&PermTarget::Client { cldbid: *cldbid }, names)
                        .await?;
                }
                Ok(Vec::new())
            }
            PlanOp::SetChannelClientPerms {
                path,
                cldbid,
                perms,
            } => {
                let cid = self.channel_cid(ctx, path).await?;
                if write {
                    admin
                        .set_permissions(
                            &PermTarget::ChannelClient {
                                cid,
                                cldbid: *cldbid,
                            },
                            perms,
                        )
                        .await?;
                }
                Ok(Vec::new())
            }
            PlanOp::RemoveChannelClientPerms {
                path,
                cldbid,
                names,
            } => {
                let cid = self.channel_cid(ctx, path).await?;
                if write {
                    admin
                        .remove_permissions(
                            &PermTarget::ChannelClient {
                                cid,
                                cldbid: *cldbid,
                            },
                            names,
                        )
                        .await?;
                }
                Ok(Vec::new())
            }
            PlanOp::SetServerSetting { key, value } => {
                if write {
                    // UNA clave por paso → UN `serveredit` con ese único par.
                    let mut props = BTreeMap::new();
                    props.insert(key.clone(), value.clone());
                    admin.server_edit(&props).await?;
                }
                Ok(Vec::new())
            }
        }
    }

    /// cid de la ruta `path`: PRIMERO el mapa de esta run (el id devuelto
    /// por el propio create es la verdad), LUEGO el estado vivo
    /// (`resolve::resolve_channel`: camina la ruta por niveles con
    /// normalización U+0332 y lista hermanos en el fallo).
    async fn channel_cid(&self, ctx: &RunContext, path: &str) -> Result<u32, ApiError> {
        if let Some(cid) = ctx.channel_paths.get(path) {
            return Ok(*cid);
        }
        match resolve_channel(&*self.admin, &ChannelRef::Path(path.to_owned())).await {
            Ok(cid) => Ok(cid),
            Err(ResolveError::Api(e)) => Err(e),
            Err(other) => Err(unresolved("channel", path, other)),
        }
    }

    /// sgid/cgid del nombre `name` dentro de `kind`: mapa de esta run
    /// primero, luego el estado vivo (`resolve::resolve_group`, exacto y
    /// case-sensitive; ambiguo → desambiguación automática).
    async fn group_id(
        &self,
        ctx: &RunContext,
        kind: GroupKind,
        name: &str,
    ) -> Result<u32, ApiError> {
        let planned = match kind {
            GroupKind::Server => ctx.server_groups.get(name),
            GroupKind::Channel => ctx.channel_groups.get(name),
        };
        if let Some(id) = planned {
            return Ok(*id);
        }
        match resolve_group(&*self.admin, kind, &GroupRef::Name(name.to_owned())).await {
            Ok(id) => Ok(id),
            Err(ResolveError::Ambiguous {
                what,
                reference,
                candidates,
            }) => {
                // Servidores reales duplican nombres entre PLANTILLA (type 0)
                // y NORMAL (type 1) — p. ej. dos "Channel Admin". Los planes
                // restauran asignaciones tomadas de grupos NORMALES: ante
                // ambigüedad, preferir el único grupo type 1 con ese nombre.
                let groups = match kind {
                    GroupKind::Server => self.admin.server_groups().await?,
                    GroupKind::Channel => self.admin.channel_groups().await?,
                };
                let normales: Vec<_> = groups
                    .iter()
                    .filter(|g| g.name.as_str() == name && g.type_ == Some(1))
                    .collect();
                match normales.len() {
                    1 => Ok(normales[0].id),
                    // Sin desambiguación posible: el error original con los
                    // candidatos reales.
                    _ => Err(unresolved(
                        kind_label(kind),
                        name,
                        ResolveError::Ambiguous {
                            what,
                            reference,
                            candidates,
                        },
                    )),
                }
            }
            Err(ResolveError::Api(e)) => Err(e),
            Err(other) => Err(unresolved(kind_label(kind), name, other)),
        }
    }

    /// cid del canal que [`PlanOp::MoveChannel`] va a MOVER. El op lleva el
    /// path DESTINO (el planner emite `path = new_path` para cada
    /// `Change::ChannelMoved`), así que el canal puede estar todavía VIVIENDO
    /// en su ruta vieja. Orden de resolución:
    /// 1. el mapa de ESTA run por el path destino (move de un create propio);
    /// 2. el estado vivo por el path destino (reordenar: la ruta no cambió);
    /// 3. por NOMBRE HOJA en el árbol vivo — sólo si es ÚNICO (el differ sólo
    ///    emite `ChannelMoved` cuando la hoja coincide y props/perms son
    ///    idénticos; con hojas duplicadas no se puede desambiguar y se falla
    ///    con los candidatos para que la IA re-planifique).
    async fn moved_cid(&self, ctx: &RunContext, path: &str) -> Result<u32, ApiError> {
        if let Some(cid) = ctx.channel_paths.get(path) {
            return Ok(*cid);
        }
        let channels = match resolve_channel(&*self.admin, &ChannelRef::Path(path.to_owned())).await
        {
            Ok(cid) => return Ok(cid),
            Err(ResolveError::NotFound { .. }) => self.admin.channels().await?,
            Err(other) => return Err(unresolved("channel", path, other)),
        };
        let leaf = leaf_of(path);
        let want = Catalog::normalize(leaf);
        let mut matches: Vec<&Channel> = channels
            .iter()
            .filter(|c| Catalog::normalize(&c.name) == want)
            .collect();
        matches.sort_by_key(|c| c.cid);
        match matches.as_slice() {
            [only] => Ok(only.cid),
            [] => Err(unresolved(
                "channel",
                path,
                ResolveError::NotFound {
                    what: "channel",
                    reference: path.to_owned(),
                    hint: None,
                },
            )),
            many => Err(ApiError::Inconsistent(format!(
                "cannot resolve channel '{path}' for the move: the leaf name '{leaf}' matches {} \
                 channels ({}); disambiguate by id and re-plan",
                many.len(),
                many.iter()
                    .map(|c| format!("cid={} '{}'", c.cid, c.name))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    /// Pre-snapshot: captura el estado ANTES del plan y lo escribe de forma
    /// ATÓMICA (tmp + rename). Cualquier fallo sube como `Err`: el plan no
    /// se aplica sin su backup.
    ///
    /// Fase 5 §A / v2 T1: `partial_scope: None` = captura COMPLETA
    /// ([`capture`], el camino histórico de los planes multi-paso);
    /// `Some(partial)` = la REBANADA actual del objetivo parcial
    /// ([`capture_restore_slice`]). Un snapshot no-parcial aquí es misuse:
    /// fail-safe a full con la nota en el log (nunca captura menos de lo
    /// pedido por sorpresa).
    async fn write_pre_snapshot(
        &self,
        path: &Path,
        partial_scope: Option<&Snapshot>,
    ) -> Result<PathBuf, ApiError> {
        let snap = match partial_scope {
            None => capture(&*self.inner).await?,
            Some(partial) if partial.is_partial() => {
                capture_restore_slice(&*self.inner, partial).await?
            }
            Some(not_partial) => {
                tracing::warn!(
                    scope = not_partial.scope.as_deref().unwrap_or(""),
                    "apply_scoped: partial_scope is NOT a partial snapshot; falling back to a \
                     FULL pre-snapshot / el scope NO es un snapshot parcial: se cae a \
                     pre-snapshot COMPLETO"
                );
                capture(&*self.inner).await?
            }
        };
        let json = snap.to_json().expect("Snapshot siempre serializa");
        atomic_write(path, json.as_bytes()).map_err(|e| {
            ApiError::InvalidInput(format!(
                "cannot write the pre-snapshot to {}: {e}",
                path.display()
            ))
        })?;
        Ok(path.to_path_buf())
    }
}

// ------------------------------------------------- contexto de run ----

/// Contexto de resolución de UNA run: los ids creados en ella. Se consulta
/// ANTES que el estado vivo (el id devuelto por el propio create manda,
/// aunque la vista del servidor tarde o resuelva ambiguo).
#[derive(Debug, Default)]
struct RunContext {
    /// Ruta completa → cid (placeholder 0 en dry-run: nunca se escribe).
    channel_paths: BTreeMap<String, u32>,
    /// Nombre → sgid de los grupos de servidor creados en esta run.
    server_groups: BTreeMap<String, u32>,
    /// Nombre → cgid de los grupos de canal creados en esta run.
    channel_groups: BTreeMap<String, u32>,
}

impl RunContext {
    fn channel(&mut self, path: &str, cid: u32) {
        self.channel_paths.insert(path.to_owned(), cid);
    }

    fn unchannel(&mut self, path: &str) {
        self.channel_paths.remove(path);
    }

    fn group(&mut self, kind: GroupKind, name: &str, id: u32) {
        match kind {
            GroupKind::Server => {
                self.server_groups.insert(name.to_owned(), id);
            }
            GroupKind::Channel => {
                self.channel_groups.insert(name.to_owned(), id);
            }
        }
    }

    fn ungroup(&mut self, kind: GroupKind, name: &str) {
        match kind {
            GroupKind::Server => {
                self.server_groups.remove(name);
            }
            GroupKind::Channel => {
                self.channel_groups.remove(name);
            }
        }
    }
}

// ------------------------------------------------------- helpers ----

/// Error canónico de resolución fallida en el executor: `Inconsistent` que
/// NOMBRA la entidad y explica la salida (re-planificar). Los errores de
/// servidor/transporte suben tal cual ([`ResolveError::Api`]).
fn unresolved(what: &str, reference: &str, e: ResolveError) -> ApiError {
    ApiError::Inconsistent(format!(
        "cannot resolve {what} '{reference}': {e} — the plan references an entity that is \
         neither in the current server nor created by this run; re-plan against a fresh state"
    ))
}

/// Etiqueta de grupo para errores e ids creados (`server group`/`channel group`).
fn kind_label(kind: GroupKind) -> &'static str {
    match kind {
        GroupKind::Server => "server group",
        GroupKind::Channel => "channel group",
    }
}

/// [`PermTarget`] de un grupo según su kind (mismo reparto que el planner).
fn group_target(kind: GroupKind, id: u32) -> PermTarget {
    match kind {
        GroupKind::Server => PermTarget::ServerGroup { sgid: id },
        GroupKind::Channel => PermTarget::ChannelGroup { cgid: id },
    }
}

/// Ruta del padre de `path` (`None` si ya está en raíz). Misma convención
/// que `diff::channel_path` (el `/` no se escapa).
fn parent_of(path: &str) -> Option<String> {
    path.rsplit_once('/').map(|(parent, _)| parent.to_owned())
}

/// Último segmento de una ruta (nombre hoja). Igual que `planner::leaf_of`.
fn leaf_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Ops de creación: en dry-run aún no hay ids reales (`will_create`).
fn is_create(op: &PlanOp) -> bool {
    matches!(
        op,
        PlanOp::CreateChannel { .. } | PlanOp::CreateGroup { .. } | PlanOp::CopyGroup { .. }
    )
}

/// Nombre corto del op (COPIA del vocabulario de `planner::op_name` — es
/// privado y este módulo no puede importarlo; mantener en sync).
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

/// Escritura ATÓMICA del snapshot: fichero oculto `.{nombre}.tmp` en el
/// MISMO directorio + rename (el rename es atómico en el mismo filesystem).
/// Si algo falla, el tmp se limpia: nunca queda basura junto al snapshot.
fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "snapshot path has no file name",
        )
    })?;
    let tmp = dir.join(format!(".{}.tmp", name.to_string_lossy()));
    let result = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

// ---------------------------------------------------------- tests ----

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeServer;
    use crate::guards::GuardConfig;
    use crate::model::{Channel, ChannelProps, ClientRef, Group, PermEntry, PermValue};
    use crate::snapshot::{CaptureScope, capture_scoped};

    // ---- claves del plan rico ----
    const GRP: &str = "[mcp-test] 34 exec VIP";
    const CGRP: &str = "[mcp-test] 34 exec host";
    const ROOT: &str = "[mcp-test] 34 exec root";
    const SUB: &str = "[mcp-test] 34 exec root/[mcp-test] 34 exec sub";
    const WELCOME: &str = "Welcome on another TeaSpeak server";

    // ---- Ayudas ----

    fn entry(name: &str, value: PermValue) -> PermEntry {
        PermEntry {
            name: name.to_owned(),
            id: None,
            value,
            negated: false,
            skip: false,
        }
    }

    fn pi(name: &str, v: i64) -> PermEntry {
        entry(name, PermValue::Int(v))
    }

    fn pbv(name: &str) -> PermEntry {
        entry(name, PermValue::Bool(true))
    }

    fn permanent() -> ChannelProps {
        ChannelProps {
            flag_permanent: Some(true),
            ..ChannelProps::default()
        }
    }

    /// Config del perfil de pruebas: protegido [9], EDITOR cldbid 1 con
    /// grupos [9], nivel de identidad 8 (el seed del fake), SIN modo test.
    fn guard_cfg() -> GuardConfig {
        GuardConfig {
            protected_server_groups: vec![9],
            editor_cldbid: 1,
            editor_groups: vec![9],
            identity_security_level: 8,
            ..GuardConfig::default()
        }
    }

    /// Executor sobre el fake: `inner` y `admin` comparten estado (clonar
    /// el FakeServer comparte el Arc interno), así que las lecturas frescas
    /// vía `inner` ven lo que `admin` escribió.
    fn exec(s: &FakeServer) -> Executor<FakeServer> {
        Executor::new(
            Arc::new(s.clone()),
            Arc::new(GuardedApi::new(s.clone(), guard_cfg())),
        )
    }

    /// Paso hecho a mano. `destructive = false`: el executor NO lee ese
    /// flag (la enforcement son los guards); el planner lo fija cuando el
    /// plan sale de `plan_from_diff`.
    fn step(id: usize, op: PlanOp, entity: &str) -> PlanStep {
        PlanStep {
            id,
            op,
            entity: entity.to_owned(),
            destructive: false,
        }
    }

    fn hand_plan(steps: Vec<PlanStep>) -> ChangePlan {
        ChangePlan {
            plan_id: "hand-made".into(),
            plan_hash: "hand-made".into(),
            created_at: 0,
            steps,
            warnings: Vec::new(),
        }
    }

    /// Cliente conectado de prueba (el fake ya trae al EDITOR cldbid 1).
    fn bob() -> ClientRef {
        ClientRef {
            cldbid: 2,
            clid: Some(2),
            nickname: "Bob".into(),
            uid: Some("uid==bob".into()),
            server_groups: Vec::new(),
            channel_group: None,
            channel: Some(1),
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bed-core-exec-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// El plan rico del brief: crear grupo → perms de grupo (lote, con un
    /// exclusivo TeaSpeak) → grupo de canal → canal padre → canal hijo →
    /// perms de canal → miembro → asignación → ajuste del servidor.
    fn rich_plan() -> ChangePlan {
        hand_plan(vec![
            step(
                0,
                PlanOp::CreateGroup {
                    kind: GroupKind::Server,
                    name: GRP.into(),
                    type_: Some(1),
                },
                &format!("server group '{GRP}'"),
            ),
            step(
                1,
                PlanOp::CreateGroup {
                    kind: GroupKind::Channel,
                    name: CGRP.into(),
                    type_: Some(1),
                },
                &format!("channel group '{CGRP}'"),
            ),
            step(
                2,
                PlanOp::SetGroupPerms {
                    kind: GroupKind::Server,
                    name: GRP.into(),
                    perms: vec![
                        pbv("b_playlist_create"), // exclusivo TeaSpeak
                        pi("i_client_talk_power", 25),
                        pbv("b_channel_create_temporary"),
                    ],
                },
                &format!("server group '{GRP}'"),
            ),
            step(
                3,
                PlanOp::CreateChannel {
                    path: ROOT.into(),
                    parent_path: None,
                    name: ROOT.into(),
                    props: permanent(),
                },
                ROOT,
            ),
            step(
                4,
                PlanOp::CreateChannel {
                    path: SUB.into(),
                    parent_path: Some(ROOT.into()),
                    name: "[mcp-test] 34 exec sub".into(),
                    props: permanent(),
                },
                SUB,
            ),
            step(
                5,
                PlanOp::SetChannelPerms {
                    path: SUB.into(),
                    perms: vec![pi("i_channel_needed_join_power", 10)],
                },
                SUB,
            ),
            step(
                6,
                PlanOp::AddGroupMember {
                    sgid_name: GRP.into(),
                    cldbid: 2,
                    nickname: "Bob".into(),
                },
                &format!("server group '{GRP}' member cldbid 2 'Bob'"),
            ),
            step(
                7,
                PlanOp::AssignChannelGroup {
                    path: SUB.into(),
                    cgid_name: CGRP.into(),
                    cldbid: 1,
                },
                SUB,
            ),
            step(
                8,
                PlanOp::SetServerSetting {
                    key: "virtualserver_welcomemessage".into(),
                    value: "[mcp-test] 34 exec welcome".into(),
                },
                "virtualserver_welcomemessage",
            ),
        ])
    }

    // ---- Full apply ----

    #[tokio::test]
    async fn full_apply_applies_every_step_records_ids_and_pre_snapshots_before_state() {
        let s = FakeServer::new();
        s.add_client(bob());
        let dir = temp_dir("full");
        let snap_path = dir.join("pre.json");

        let report = exec(&s)
            .apply(&rich_plan(), Some(&snap_path))
            .await
            .expect("apply");

        // ---- reporte: TODO aplicado, ids creados grabados ----
        assert!(report.failed.is_none(), "{:?}", report.failed);
        assert!(report.pending.is_empty());
        assert!(
            report.warnings.is_empty(),
            "plan sin moves rancios: sin avisos: {:?}",
            report.warnings
        );
        assert_eq!(report.applied.len(), 9);
        let ids: Vec<usize> = report.applied.iter().map(|a| a.id).collect();
        assert_eq!(ids, (0..9).collect::<Vec<_>>());
        assert_eq!(
            report.applied[0].created_ids,
            vec![CreatedId {
                what: "server group".into(),
                name: GRP.into(),
                id: 15
            }]
        );
        assert_eq!(
            report.applied[1].created_ids,
            vec![CreatedId {
                what: "channel group".into(),
                name: CGRP.into(),
                id: 16
            }]
        );
        assert_eq!(
            report.applied[3].created_ids,
            vec![CreatedId {
                what: "channel".into(),
                name: ROOT.into(),
                id: 2
            }]
        );
        assert_eq!(
            report.applied[4].created_ids,
            vec![CreatedId {
                what: "channel".into(),
                name: SUB.into(),
                id: 3
            }]
        );
        for i in [2, 5, 6, 7, 8] {
            assert!(
                report.applied[i].created_ids.is_empty(),
                "el paso {i} no crea ids"
            );
            assert!(!report.applied[i].will_create, "apply: nunca will_create");
        }

        // ---- estado fresco vía inner: el fake refleja TODOS los cambios ----
        let channels = s.channels().await.expect("channels");
        let root = channels.iter().find(|c| c.cid == 2).expect("root");
        assert_eq!(root.name, ROOT);
        assert_eq!(root.parent, None);
        let sub = channels.iter().find(|c| c.cid == 3).expect("sub");
        assert_eq!(sub.parent, Some(2));
        let sub_perms = s
            .permissions(&PermTarget::Channel { cid: 3 })
            .await
            .expect("perms del sub");
        assert!(
            sub_perms
                .iter()
                .any(|p| p.name == "i_channel_needed_join_power" && p.value == PermValue::Int(10))
        );
        let sg = s
            .permissions(&PermTarget::ServerGroup { sgid: 15 })
            .await
            .expect("perms del grupo");
        assert!(
            sg.iter()
                .any(|p| p.name == "b_playlist_create" && p.value == PermValue::Bool(true))
        );
        assert!(
            sg.iter()
                .any(|p| p.name == "i_client_talk_power" && p.value == PermValue::Int(25))
        );
        assert!(sg.iter().any(|p| p.name == "b_channel_create_temporary"));
        assert!(
            sg.iter().any(|p| p.name == "b_group_is_permanent"),
            "quirk type=1 del fake"
        );
        let bob_groups = s
            .client_db_info(2)
            .await
            .expect("info")
            .expect("bob")
            .server_groups;
        assert!(
            bob_groups.contains(&15),
            "Bob quedó en el grupo: {bob_groups:?}"
        );
        let editor = s.client_db_info(1).await.expect("info").expect("editor");
        assert_eq!(
            editor.channel_group,
            Some(16),
            "asignación de grupo de canal al EDITOR"
        );
        assert_eq!(
            s.server_info().await.expect("info").welcome,
            "[mcp-test] 34 exec welcome"
        );

        // ---- pre-snapshot: Some, parseable y del estado ANTES ----
        assert_eq!(report.pre_snapshot.as_deref(), Some(snap_path.as_path()));
        let text = std::fs::read_to_string(&snap_path).expect("leer el pre-snapshot");
        let before = Snapshot::from_json(&text).expect("parsear el pre-snapshot");
        assert!(
            before.channels.iter().all(|c| c.name != ROOT),
            "el snapshot es del ANTES"
        );
        assert!(before.server_groups.iter().all(|g| g.name != GRP));
        assert_eq!(before.server.welcome, WELCOME);
        assert!(
            before
                .channels
                .iter()
                .any(|c| c.props.flag_default == Some(true)),
            "el snapshot trae el fixture previo"
        );

        // ---- escritura atómica: el tmp no queda tirado ----
        let mut entries: Vec<String> = std::fs::read_dir(&dir)
            .expect("dir")
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        entries.sort();
        assert_eq!(
            entries,
            vec!["pre.json".to_owned()],
            "sin ficheros .tmp residuales: {entries:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    // ---- Traducción de ids en runtime ----

    #[tokio::test]
    async fn id_translation_resolves_this_run_creates_not_stale_ids() {
        let s = FakeServer::new();
        // Canal «viejo» con la MISMA ruta que el plan borra y recrea (el
        // flujo rename del planner: delete+create). Si el executor resolviera
        // un cid RANCIO, el set de perms del paso 2 chocaría con 768 (el
        // canal viejo ya no existe) y nada caería en el cid NUEVO.
        s.add_channel(Channel {
            cid: 10,
            parent: None,
            order: None,
            name: "[mcp-test] 34 exec sub".into(),
            props: permanent(),
        });
        s.set_perms(
            PermTarget::Channel { cid: 10 },
            vec![pi("i_client_talk_power", 5)],
        );

        const P: &str = "[mcp-test] 34 exec sub";
        let plan = hand_plan(vec![
            step(
                0,
                PlanOp::DeleteChannel {
                    path: P.into(),
                    force: false,
                },
                P,
            ),
            step(
                1,
                PlanOp::CreateChannel {
                    path: P.into(),
                    parent_path: None,
                    name: P.into(),
                    props: permanent(),
                },
                P,
            ),
            step(
                2,
                PlanOp::SetChannelPerms {
                    path: P.into(),
                    perms: vec![pi("i_client_talk_power", 25)],
                },
                P,
            ),
        ]);

        let report = exec(&s).apply(&plan, None).await.expect("apply");
        assert!(report.failed.is_none(), "{:?}", report.failed);
        assert_eq!(report.applied.len(), 3);
        // El create devolvió un cid NUEVO (el viejo era 10) y quedó en el
        // mapa de esta run: los perms del paso 2 cayeron AHÍ.
        assert_eq!(
            report.applied[1].created_ids,
            vec![CreatedId {
                what: "channel".into(),
                name: P.into(),
                id: 11
            }]
        );
        let channels = s.channels().await.expect("channels");
        assert_eq!(
            channels.iter().filter(|c| c.name == P).count(),
            1,
            "una sola entidad con esa ruta"
        );
        let fresh = channels.iter().find(|c| c.name == P).expect("recreado");
        assert_eq!(fresh.cid, 11);
        let perms = s
            .permissions(&PermTarget::Channel { cid: 11 })
            .await
            .expect("perms del cid nuevo");
        assert!(
            perms
                .iter()
                .any(|p| p.name == "i_client_talk_power" && p.value == PermValue::Int(25)),
            "perms en el cid NUEVO: {perms:?}"
        );
        assert!(
            perms.iter().all(|p| p.value != PermValue::Int(5)),
            "el valor del canal viejo no sobrevive: {perms:?}"
        );
    }

    // ---- Parada en el primer error ----

    #[tokio::test]
    async fn stop_on_first_error_records_applied_failed_and_pending() {
        let s = FakeServer::new();
        const OK: &str = "[mcp-test] 34 exec stop";
        const MISSING: &str = "[mcp-test] 34 exec missing";
        let plan = hand_plan(vec![
            step(
                0,
                PlanOp::CreateChannel {
                    path: OK.into(),
                    parent_path: None,
                    name: OK.into(),
                    props: permanent(),
                },
                OK,
            ),
            step(
                1,
                PlanOp::SetChannelPerms {
                    path: OK.into(),
                    perms: vec![pbv("b_video_screen")],
                },
                OK,
            ),
            step(
                2,
                PlanOp::SetGroupPerms {
                    kind: GroupKind::Server,
                    name: MISSING.into(),
                    perms: vec![pbv("b_video_screen")],
                },
                &format!("server group '{MISSING}'"),
            ),
            step(
                3,
                PlanOp::CreateChannel {
                    path: "[mcp-test] 34 exec stop2".into(),
                    parent_path: None,
                    name: "[mcp-test] 34 exec stop2".into(),
                    props: permanent(),
                },
                "[mcp-test] 34 exec stop2",
            ),
            step(
                4,
                PlanOp::AddGroupMember {
                    sgid_name: MISSING.into(),
                    cldbid: 2,
                    nickname: "Bob".into(),
                },
                &format!("server group '{MISSING}' member cldbid 2"),
            ),
            step(
                5,
                PlanOp::SetServerSetting {
                    key: "virtualserver_welcomemessage".into(),
                    value: "[mcp-test] 34 nunca".into(),
                },
                "virtualserver_welcomemessage",
            ),
        ]);

        // La run TERMINA (Ok) aunque un paso falle: el reporte es parcial.
        let report = exec(&s).apply(&plan, None).await.expect("reporte parcial");
        assert_eq!(
            report.applied.iter().map(|a| a.id).collect::<Vec<_>>(),
            vec![0, 1],
            "los pasos 0-1 sí se aplicaron"
        );
        let failed = report.failed.expect("el paso 2 detiene la run");
        assert_eq!(failed.id, 2);
        assert_eq!(failed.op, "set_group_perms");
        assert!(
            failed.error.contains("cannot resolve server group"),
            "el error explica el fallo: {}",
            failed.error
        );
        assert!(
            failed.error.contains(MISSING),
            "el error NOMBRA la entidad: {}",
            failed.error
        );
        assert_eq!(report.pending, vec![3, 4, 5], "ids nunca intentados");

        // El fake refleja SOLO los pasos 0-1.
        let channels = s.channels().await.expect("channels");
        assert!(channels.iter().any(|c| c.name == OK));
        assert!(
            channels
                .iter()
                .all(|c| c.name != "[mcp-test] 34 exec stop2")
        );
        let perms = s
            .permissions(&PermTarget::Channel { cid: 2 })
            .await
            .expect("perms");
        assert!(perms.iter().any(|p| p.name == "b_video_screen"));
        assert!(
            s.server_groups()
                .await
                .expect("groups")
                .iter()
                .all(|g| g.name != MISSING),
            "el grupo inexistente nunca se creó"
        );
        assert_eq!(
            s.server_info().await.expect("info").welcome,
            WELCOME,
            "el paso 5 nunca se intentó"
        );
    }

    // ---- Bloqueo de guard sobre un plan hecho a mano ----

    #[tokio::test]
    async fn guard_blocked_hand_made_step_lands_in_failed() {
        let s = FakeServer::new();
        let plan = hand_plan(vec![
            step(
                0,
                PlanOp::CreateGroup {
                    kind: GroupKind::Server,
                    name: "[mcp-test] 34 exec g2".into(),
                    type_: Some(1),
                },
                "server group '[mcp-test] 34 exec g2'",
            ),
            // El planner lo habría rechazado temprano; el executor debe
            // SOBREVIVIR a planes hechos a mano: apuntar el grupo por
            // defecto al protegido 9 → G2 del GuardedApi vivo.
            step(
                1,
                PlanOp::SetServerSetting {
                    key: "virtualserver_default_servergroup".into(),
                    value: "9".into(),
                },
                "virtualserver_default_servergroup",
            ),
            step(
                2,
                PlanOp::SetServerSetting {
                    key: "virtualserver_welcomemessage".into(),
                    value: "[mcp-test] 34 nunca".into(),
                },
                "virtualserver_welcomemessage",
            ),
        ]);

        let report = exec(&s).apply(&plan, None).await.expect("run terminada");
        assert_eq!(report.applied.len(), 1, "solo el paso 0");
        let failed = report.failed.expect("G2 detiene la run");
        assert_eq!(failed.id, 1);
        assert!(failed.error.contains("G2"), "{}", failed.error);
        assert!(failed.error.contains("protected"), "{}", failed.error);
        assert_eq!(report.pending, vec![2]);

        // El fake quedó intacto: la clave de grupo por defecto NO se escribió.
        assert!(
            !s.server_info()
                .await
                .expect("info")
                .properties
                .contains_key("virtualserver_default_servergroup")
        );
        // Y el paso 0 sí dejó su huella (sgid 15).
        assert!(
            s.server_groups()
                .await
                .expect("groups")
                .iter()
                .any(|g| g.id == 15)
        );
    }

    // ---- Dry-run ----

    #[tokio::test]
    async fn dry_run_resolves_without_writing_and_flags_unresolvable() {
        let s = FakeServer::new();
        s.add_client(bob());
        let fingerprint = || async {
            ChangePlan::state_fingerprint(&crate::snapshot::capture(&s).await.expect("capture"))
        };
        let before = fingerprint().await;

        let report = exec(&s).dry_run(&rich_plan()).await.expect("dry_run");
        assert!(report.failed.is_none(), "{:?}", report.failed);
        assert!(report.pending.is_empty());
        assert_eq!(report.applied.len(), 9);
        assert!(
            report.pre_snapshot.is_none(),
            "el dry-run NO captura snapshot"
        );
        // Los creates se marcan will_create y SIN ids; el resto resuelve
        // contra el estado vivo o contra los creates del propio plan.
        for a in &report.applied {
            let creates = matches!(a.id, 0 | 1 | 3 | 4);
            assert_eq!(a.will_create, creates, "step {}: will_create", a.id);
            if creates {
                assert!(a.created_ids.is_empty(), "dry-run: sin ids reales");
            }
        }
        assert_eq!(report.applied[5].entity, SUB, "el perms del sub resolvió");
        assert!(
            report.applied[7].entity == SUB && report.applied[2].entity.contains(GRP),
            "miembro y asignación resolvieron contra los creates planificados"
        );

        // NADA cambió en el fake (huella canónica; el reloj no es estado).
        let after = fingerprint().await;
        assert_eq!(before, after, "el dry_run es de solo-lectura");

        // Un plan que referencia un canal INEXISTENTE queda marcado.
        let bad = hand_plan(vec![
            step(
                0,
                PlanOp::EditChannel {
                    path: "[mcp-test] 34 exec ghost".into(),
                    props: ChannelProps {
                        topic: Some("[mcp-test] x".into()),
                        ..ChannelProps::default()
                    },
                },
                "channel '[mcp-test] 34 exec ghost'",
            ),
            step(
                1,
                PlanOp::CreateChannel {
                    path: "[mcp-test] 34 exec fine".into(),
                    parent_path: None,
                    name: "[mcp-test] 34 exec fine".into(),
                    props: permanent(),
                },
                "[mcp-test] 34 exec fine",
            ),
        ]);
        let report = exec(&s).dry_run(&bad).await.expect("dry_run");
        let failed = report.failed.expect("el paso 0 no resuelve");
        assert_eq!(failed.id, 0);
        assert_eq!(failed.op, "edit_channel");
        assert!(
            failed.error.contains("[mcp-test] 34 exec ghost"),
            "{}",
            failed.error
        );
        assert_eq!(report.pending, vec![1]);
        assert!(report.applied.is_empty());
        let after2 = fingerprint().await;
        assert_eq!(before, after2, "sigue sin cambios");
    }

    // ---- MoveChannel con new_parent_path: None (planner nota 2) ----

    #[tokio::test]
    async fn move_channel_none_parent_derives_parent_from_path() {
        let s = FakeServer::new();
        s.add_channel(Channel {
            cid: 10,
            parent: None,
            order: None,
            name: "Lobby".into(),
            props: permanent(),
        });
        s.add_channel(Channel {
            cid: 11,
            parent: Some(10),
            order: Some(0),
            name: "[mcp-test] 34 exec m".into(),
            props: permanent(),
        });
        // Hermano vivo bajo el MISMO padre: el `order` del plan es el cid
        // del canal PRECEDENTE (semántica del cable), así que un orden
        // válido pasa TAL CUAL al channelmove.
        s.add_channel(Channel {
            cid: 12,
            parent: Some(10),
            order: None,
            name: "[mcp-test] 34 exec sib".into(),
            props: permanent(),
        });

        // (1) path con padre + new_parent_path: None ⇒ REORDENAR en el MISMO
        //     padre: el padre SIEMPRE sale de parent_of(path).
        let plan = hand_plan(vec![step(
            0,
            PlanOp::MoveChannel {
                path: "Lobby/[mcp-test] 34 exec m".into(),
                new_parent_path: None,
                order: Some(12),
            },
            "channel 'Lobby/[mcp-test] 34 exec m' (order)",
        )]);
        let report = exec(&s).apply(&plan, None).await.expect("apply");
        assert!(report.failed.is_none(), "{:?}", report.failed);
        assert!(
            report.warnings.is_empty(),
            "order válido: sin avisos: {:?}",
            report.warnings
        );
        let ch = s
            .channels()
            .await
            .expect("channels")
            .into_iter()
            .find(|c| c.cid == 11)
            .expect("moved");
        assert_eq!(ch.parent, Some(10), "sigue bajo Lobby");
        assert_eq!(ch.order, Some(12), "reordenado tras el hermano 12");

        // (2) path ya en forma raíz + new_parent_path: None ⇒ mover a RAÍZ.
        let plan = hand_plan(vec![step(
            0,
            PlanOp::MoveChannel {
                path: "[mcp-test] 34 exec m".into(),
                new_parent_path: None,
                order: None,
            },
            "channel '[mcp-test] 34 exec m' -> raíz",
        )]);
        let report = exec(&s).apply(&plan, None).await.expect("apply");
        assert!(report.failed.is_none(), "{:?}", report.failed);
        let ch = s
            .channels()
            .await
            .expect("channels")
            .into_iter()
            .find(|c| c.cid == 11)
            .expect("moved");
        assert_eq!(ch.parent, None, "a raíz");
    }

    // ---- MoveChannel con order rancio (regresión del restore de Fase 7) ----

    #[tokio::test]
    async fn move_channel_stale_order_cid_moves_without_order_and_warns() {
        let s = FakeServer::new();
        s.add_channel(Channel {
            cid: 10,
            parent: None,
            order: None,
            name: "Lobby".into(),
            props: permanent(),
        });
        s.add_channel(Channel {
            cid: 11,
            parent: Some(10),
            order: Some(0),
            name: "[mcp-test] 34 exec m".into(),
            props: permanent(),
        });

        // (1) El `order` del plan es el cid del hermano precedente EN EL
        //     SNAPSHOT (12): ese canal ya NO existe en el estado actual (fue
        //     borrado). El servidor real rechaza `channelmove order=12` con
        //     `error id=768 invalid channelID` y el restore quedaría
        //     PARTIAL — la posición es cosmética y NUNCA debe abortar la
        //     run: se OMITE el order y queda un warning.
        let plan = hand_plan(vec![step(
            0,
            PlanOp::MoveChannel {
                path: "Lobby/[mcp-test] 34 exec m".into(),
                new_parent_path: None,
                order: Some(12),
            },
            "channel 'Lobby/[mcp-test] 34 exec m' (order)",
        )]);
        let report = exec(&s).apply(&plan, None).await.expect("apply");
        assert!(
            report.failed.is_none(),
            "el move rancio NO aborta: {:?}",
            report.failed
        );
        assert_eq!(report.applied.len(), 1, "el paso cuenta como aplicado");
        assert_eq!(
            report.warnings.len(),
            1,
            "el cid rancio deja UN aviso: {:?}",
            report.warnings
        );
        assert!(
            report.warnings[0].contains("cid=12"),
            "el aviso NOMBRA el cid rancio: {}",
            report.warnings[0]
        );
        assert!(
            report.warnings[0].contains("move_channel")
                && report.warnings[0].contains("Lobby/[mcp-test] 34 exec m"),
            "el aviso identifica el paso: {}",
            report.warnings[0]
        );
        let ch = s
            .channels()
            .await
            .expect("channels")
            .into_iter()
            .find(|c| c.cid == 11)
            .expect("moved");
        assert_eq!(ch.parent, Some(10), "el padre se aplicó igual");
        assert_eq!(ch.order, None, "sin order: posición por defecto");

        // (2) El cid EXISTE pero NO es hermano bajo el mismo padre (está en
        //     raíz): tampoco es una referencia de orden válida ⇒ omitido.
        s.add_channel(Channel {
            cid: 13,
            parent: None,
            order: None,
            name: "[mcp-test] 34 exec other".into(),
            props: permanent(),
        });
        let plan = hand_plan(vec![step(
            0,
            PlanOp::MoveChannel {
                path: "Lobby/[mcp-test] 34 exec m".into(),
                new_parent_path: None,
                order: Some(13),
            },
            "channel 'Lobby/[mcp-test] 34 exec m' (order)",
        )]);
        let report = exec(&s).apply(&plan, None).await.expect("apply");
        assert!(report.failed.is_none(), "{:?}", report.failed);
        assert_eq!(
            report.warnings.len(),
            1,
            "no-hermano también avisa: {:?}",
            report.warnings
        );
        let ch = s
            .channels()
            .await
            .expect("channels")
            .into_iter()
            .find(|c| c.cid == 11)
            .expect("moved");
        assert_eq!(ch.parent, Some(10));
        assert_eq!(ch.order, None, "sin order: el cid 13 no era hermano");
    }

    // ---- v2 T1: apply_scoped (pre-snapshot de rebanada) ----

    /// `apply_scoped` con `None` ES `apply`: mismo reporte (pasos aplicados,
    /// ids creados) y mismo pre-snapshot FULL (scope ausente) — el camino de
    /// `tools/changes.rs` (`PendingOp::Plan`) no cambia en nada.
    #[tokio::test]
    async fn apply_scoped_none_es_apply_con_pre_snapshot_full() {
        // Dos fakes IDÉNTICOS (mismo seed + bob) y el plan rico entero.
        let mk = || {
            let s = FakeServer::new();
            s.add_client(bob());
            s
        };
        let dir_a = temp_dir("scoped-none-a");
        let dir_b = temp_dir("scoped-none-b");
        let path_a = dir_a.join("pre.json");
        let path_b = dir_b.join("pre.json");

        let report_apply = exec(&mk())
            .apply(&rich_plan(), Some(&path_a))
            .await
            .expect("apply");
        let report_scoped = exec(&mk())
            .apply_scoped(&rich_plan(), Some(&path_b), None)
            .await
            .expect("apply_scoped None");

        // Mismo reporte salvo la RUTA del pre-snapshot (directorios
        // distintos): pasos, ids creados y fallos idénticos.
        assert_eq!(report_apply.applied, report_scoped.applied);
        assert_eq!(report_apply.failed, report_scoped.failed);
        assert_eq!(report_apply.pending, report_scoped.pending);
        assert_eq!(report_apply.warnings, report_scoped.warnings);
        assert!(report_scoped.failed.is_none(), "{:?}", report_scoped.failed);

        // Mismo pre-snapshot FULL: capturas completas del ANTES (scope
        // ausente en AMBAS, mismas secciones, reloj normalizado).
        let load = |path: &Path| {
            let mut snap =
                Snapshot::from_json(&std::fs::read_to_string(path).expect("leer el pre-snapshot"))
                    .expect("parsear el pre-snapshot");
            snap.captured_at = 0;
            snap
        };
        let (pre_a, pre_b) = (load(&path_a), load(&path_b));
        assert_eq!(pre_a, pre_b, "idéntico contenido full");
        assert_eq!(pre_a.scope, None, "apply: sin scope (histórico)");
        assert_eq!(pre_b.scope, None, "apply_scoped None: sin scope");
        assert!(!pre_a.channels.is_empty(), "captura COMPLETA");

        std::fs::remove_dir_all(&dir_a).ok();
        std::fs::remove_dir_all(&dir_b).ok();
    }

    /// `apply_scoped` con el objetivo PARCIAL de un restore: el pre-snapshot
    /// del executor es la REBANADA (scope del parcial, secciones masivas
    /// VACÍAS) y el plan se ejecuta igual (la membresía quitada vuelve).
    #[tokio::test]
    async fn apply_scoped_parcial_pre_snapshot_de_rebanada_y_ejecuta_igual() {
        // Grupo no protegido (el 9 sí) con miembro y permiso; canal ajeno
        // con permisos para probar que NADA más se toca.
        let s = FakeServer::new();
        s.add_group(Group {
            kind: GroupKind::Server,
            id: 20,
            name: GRP.into(),
            type_: Some(1),
        });
        s.add_client(ClientRef {
            cldbid: 2,
            clid: Some(2),
            nickname: "Alicia".into(),
            uid: None,
            server_groups: vec![20],
            channel_group: None,
            channel: Some(1),
        });
        s.set_perms(
            PermTarget::ServerGroup { sgid: 20 },
            vec![pi("i_client_talk_power", 25)],
        );
        s.add_channel(Channel {
            cid: 30,
            parent: None,
            order: None,
            name: "[mcp-test] 34 exec ajeno".into(),
            props: permanent(),
        });
        s.set_perms(
            PermTarget::Channel { cid: 30 },
            vec![pi("i_channel_needed_talk_power", 10)],
        );

        // El objetivo PARCIAL (pre-op) y la op: quitar a Alicia del grupo.
        let partial = capture_scoped(
            &s,
            &CaptureScope::GroupRemoveClient {
                sgid: 20,
                name: GRP.to_owned(),
            },
        )
        .await
        .expect("parcial");
        let mut baseline = capture(&s).await.expect("baseline full");
        baseline.captured_at = 0;
        exec(&s)
            .admin
            .set_server_group_member(20, 2, false)
            .await
            .expect("quitar a Alicia");

        // El plan del restore del parcial (add_group_member), hecho a mano
        // como saldría de snapshot_restore_core.
        let plan = hand_plan(vec![step(
            0,
            PlanOp::AddGroupMember {
                sgid_name: GRP.into(),
                cldbid: 2,
                nickname: "Alicia".into(),
            },
            &format!("server group '{GRP}' member cldbid 2 'Alicia'"),
        )]);

        let dir = temp_dir("scoped-partial");
        let path = dir.join("pre.json");
        let report = exec(&s)
            .apply_scoped(&plan, Some(&path), Some(&partial))
            .await
            .expect("apply_scoped");
        assert!(report.failed.is_none(), "{:?}", report.failed);
        assert_eq!(report.applied.len(), 1);
        assert_eq!(report.pre_snapshot.as_deref(), Some(path.as_path()));

        // Alicia vuelve al grupo…
        let groups = s
            .server_groups_by_client(2)
            .await
            .expect("grupos de Alicia");
        assert!(groups.contains(&20), "membresía restaurada: {groups:?}");

        // …y el pre-snapshot del executor ES la rebanada: scope del parcial,
        // UN grupo, secciones masivas VACÍAS (pesa la rebanada, no el server).
        let mut pre = Snapshot::from_json(&std::fs::read_to_string(&path).expect("leer pre"))
            .expect("parsear pre");
        pre.captured_at = 0;
        assert_eq!(
            pre.scope.as_deref(),
            Some("minimal:group_remove_client"),
            "el pre-snapshot tiene forma de parcial"
        );
        assert_eq!(pre.server_groups.len(), 1, "sólo el grupo de la rebanada");
        assert!(
            pre.server_groups[0].members.iter().all(|m| m.cldbid != 2),
            "el pre-snapshot es del ANTES del restore (Alicia fuera)"
        );
        assert!(pre.channels.is_empty(), "rebanada: sin canales");
        assert!(pre.channel_groups.is_empty());
        assert!(pre.assignments.is_empty());
        assert!(pre.client_perms.is_empty());
        assert!(pre.channel_client_perms.is_empty());

        // …y NADA más cambió: la captura post-restore ES la baseline (salvo
        // el reloj) — patrón del test end-to-end del commit 7265600.
        let mut after = capture(&s).await.expect("post-restore full");
        after.captured_at = 0;
        assert_eq!(baseline, after, "sólo la rebanada se restauró");

        std::fs::remove_dir_all(&dir).ok();
    }
}
