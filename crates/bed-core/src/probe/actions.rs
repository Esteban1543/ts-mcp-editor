//! Acciones que una probe intenta con SU PROPIA conexión (tarea 4.2): el
//! corazón de "probar permisos". Cada [`ProbeAction`] se traduce a un comando
//! crudo ([`Probe::exec`](super::Probe::exec)) y el veredicto del server se
//! mapea a [`ProbeOutcome`] (`Allowed` / `Denied{perm}` / `Error{id}` /
//! `Computed`), listo para la tabla de escenarios de 4.3 y para la IA (D10).
//!
//! # Diseño: `ActionCtx` construida por el CALLER
//!
//! `run_action` NO tiene acceso a la API de admin (solo a la conexión propia
//! de la probe), así que los ids que las acciones necesitan van resueltos en
//! [`ActionCtx`] y lo construye QUIEN LLAMA (4.3 / Fase 5), que sí tiene la
//! admin: `perm_names` desde `permission_list()`, `channel_ids` resolviendo
//! rutas vía `channels()` ([`crate::resolve::resolve_channel`]),
//! `own_channel` desde el Book de la conexión de la probe (el caller puede:
//! `probe_conn.book_snapshot()`; [`super::Probe`] no lo expone) y
//! `probe_perm_values` (valores efectivos de la probe, máximo entre SUS
//! grupos, vía `permissions(ServerGroup)`). Una ruta ausente de
//! `channel_ids` → [`ProbeOutcome::Error`] con id 0 y mensaje "unresolved
//! path": el caller DEBE resolver antes (documentado, no se adivina).
//!
//! # Hallazgos live (esta tarea): `clientmove` sin `clid` DESCONECTA
//!
//! * `JoinChannel`/`MoveTo` son self-moves (`clientmove`) y TeaSpeak exige
//!   `clid` (así viaja en caps: `clientmove clid=2 cid=6`; la declaración del
//!   protocolo en `Messages.toml` lo marca requerido): un `clientmove` sin
//!   `clid` hizo que el server soltara la conexión del probe. Por eso
//!   [`ActionCtx::own_clid`] es requerido y, si falta, `build_command` NO
//!   construye comando (`Error{id: 0}` sin tocar la red). El caller lo saca
//!   del Book de la conexión del probe (p. ej. `ProbeManager::live_probes()`).
//! * `SendChannelMessage` (live): `sendtextmessage targetmode=1 target=<cid>`
//!   desde una conexión de cliente → Error **512** `invalid clientID` (la
//!   semántica del target de canal difiere de la del ServerQuery). El
//!   veredicto se entrega tal cual; las tools de Fase 5 lo muestran.
//! * `ListFiles` (live): `channelfilelist` → Error **256** `command not
//!   found`: el comando no existe en el protocolo de cliente de TeaSpeak
//!   1.5.x.
//! * `DeleteChannel` (live): el canal creado nace con
//!   `i_channel_needed_delete_power` = poder del creador y la comparación de
//!   delete es ESTRICTA (75 vs 75 → 2568, mientras modify 75 vs 75 pasa):
//!   quien pruebe delete debe superar el needed del canal, no igualarlo.
//!
//! # Acciones de rangos/permisos sobre un TARGET (Fase 2; cable F0, spike
//! `spikes/phase1-grant`)
//!
//! Las cinco acciones nuevas actúan sobre OTRO cliente desechable
//! (`ActionCtx::target_cldbid`) o sobre el grupo scratch del caso
//! ([`ActionCtx::scratch_sgid`]); los ids viajan resueltos en el ctx y sin
//! ellos `build_command` NO construye comando (`Error{id: 0}` sin tocar la
//! red). Hechos del cable que rigen sus veredictos:
//!
//! * `AddToServerGroup`/`RemoveFromServerGroup` (`servergroupaddclient` /
//!   `servergroupdelclient`): la denegación es SIEMPRE `2568 failed_permid`
//!   SIN bit 0x8000, y nombra la COMPUERTA de cliente (202,
//!   `i_client_needed_permission_modify_power`) o el poder específico de la
//!   operación (177 `i_server_group_member_add_power`), con semántica `>=`
//!   contra `i_server_group_needed_member_add_power` del grupo objetivo.
//!   Re-asignar un grupo ya asignado NO es idempotente: el server responde
//!   **531** (fila `Error`, es el experimento).
//! * `SetChannelGroup` (`setclientchannelgroup`): compuerta 185
//!   (`i_channel_group_member_add_power`).
//! * `SetClientPermission` (`clientaddperm`): compuerta 201/202; SIN techo
//!   de valor observado (F0 E4: un valor por encima del propio poder pasa).
//! * `SetGroupPermission` (`servergroupaddperm` sobre el SCRATCH): techo
//!   GLOBAL de valor = el propio `i_permission_modify_power` del actor
//!   (2568/197 al escribir valores por encima en GRUPOS).
//!
//! El nombre del permiso se NORMALIZA (U+0332, D6) ANTES de viajar y NO se
//! valida contra el catálogo: un nombre desconocido responde 2562 y esa
//! fila ES el experimento. JAMÁS se envía la mitad grant (bit 0x8000 — F0
//! 0.3: no es escribible por el protocolo de cliente).
//!
//! # Split puro (para poder probar sin conexión)
//!
//! * [`build_command`] — acción + ctx → [`CommandBuilder`] (o el motivo por
//!   el que no hay comando: ruta sin resolver, nada que editar).
//! * [`map_outcome`] — acción + `Result<Vec<Part>, ProbeError>` + ctx →
//!   [`ProbeOutcome`]. Los tests unitarios cubren AMBOS con partes literales.
//! * [`run_action`] solo compone: build → `exec` → map.
//!
//! # Mapeo de errores (veredicto crudo del cable)
//!
//! | Error de `Probe::exec` | Outcome |
//! |---|---|
//! | `Api(Server(InsufficientPermissions{failed_permid}))` — id 2568 | `Denied{perm: perm_names[failed_permid], id: 2568, msg}` |
//! | `Api(Server(otro TsError))` (768, 772, 521…) | `Error{id: raw_id(), msg}` |
//! | `Api(Server(Timeout/Disconnected/…))` sin id | `Error{id: 0, msg}` |
//! | `Connect`/`State`/`Guard4` (no llegan de `exec`, defensivo) | `Error{id: 0, msg}` |
//!
//! # Límites que el caller DEBE respetar (run_action NO chequea)
//!
//! * Nombres: TODO canal que una probe crea debe llevar el prefijo
//!   `[mcp-test]` (G5). `run_action` envía el nombre tal cual: el prefijo lo
//!   impone 4.3 / Fase 5 al construir la acción.
//! * Tracking: el cid de un `channelcreate` exitoso llega en
//!   [`ProbeOutcome::Allowed`] (detalle `channel created cid=N`); el CALLER
//!   debe llamar [`super::ProbeManager::track_channel`] — aquí no hay
//!   auto-tracking (no hay handle del gestor).
//! * Grupos: una probe jamás recibe grupos protegidos (G4 en
//!   `assign_groups`); `run_action` no vuelve a chequearlo.
//!
//! # "Hablar" y "pedir talk power" se CALCULAN (no se intentan)
//!
//! `compute_speak` compara el talk power efectivo de la probe (máximo de
//! `i_client_talk_power` sobre SUS grupos de server, vía admin) contra
//! `i_channel_needed_talk_power` del canal (ausente = 0) y devuelve
//! [`ProbeOutcome::Computed`]: NO se envía audio. `RequestTalkPower` es
//! también `Computed` (permiso `b_client_request_talk_power` de los grupos
//! de la probe, valor precargado en `ActionCtx::probe_perm_values`): la
//! petición real de talk power es un paquete de la CAPA DE VOZ que este bot
//! no envía.

use std::collections::HashMap;

use bed_conn::codec::{CommandBuilder, Part};
use bed_conn::error::TsError;

use crate::api::{ApiError, ServerApi};
use crate::catalog::Catalog;
use crate::model::PermTarget;
use crate::resolve::{ChannelRef, resolve_channel};

use super::{Probe, ProbeError};

/// Id de error del server para permisos insuficientes (el failed_permid
/// dice QUÉ permiso faltó).
const ERR_PERMISSIONS: u32 = 2568;

/// Contexto que el CALLER prepara con la admin y pasa a [`run_action`].
///
/// Ver la doc del módulo: `run_action` no tiene API de admin, así que los
/// ids resueltos y los valores de permiso efectivos de la probe viajan aquí.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActionCtx {
    /// permid → permsid, desde `permission_list()` del admin (para nombrar
    /// el `failed_permid` de un 2568; D6: permisos por nombre).
    pub perm_names: HashMap<u32, String>,
    /// Ruta de canal (`"Padre/Hijo"`, la misma semántica de
    /// [`crate::resolve`]) → cid, resuelta por el caller vía `channels()`.
    /// Las acciones que necesitan cid miran aquí; ruta ausente →
    /// `Error{id: 0, msg: "unresolved path …"}`.
    pub channel_ids: HashMap<String, u32>,
    /// cid del canal donde la probe está AHORA (Book de su conexión; el
    /// caller lo lee — [`super::Probe`] no expone la conexión). Lo usa
    /// `SendChannelMessage` como `target`.
    pub own_channel: Option<u32>,
    /// clid propio de la probe (Book de su conexión; el caller lo obtiene,
    /// p. ej. de `ProbeManager::live_probes()`). REQUERIDO para
    /// JoinChannel/MoveTo: TeaSpeak DESCONECTA al cliente que envía
    /// `clientmove` sin `clid` (hallazgo live de esta tarea; la declaración
    /// del protocolo `Messages.toml` marca `clid` requerido). Sin él →
    /// `Error{id: 0}` SIN tocar la red, para no matar la conexión.
    pub own_clid: Option<u32>,
    /// Valores efectivos de la probe por permsid (máximo entre SUS grupos de
    /// server, vía admin — [`max_group_perm`]); lo usa el veredicto
    /// `Computed` de `RequestTalkPower`.
    pub probe_perm_values: HashMap<String, i64>,
    /// cldbid de la probe TARGET del caso (el "otro bot" sobre el que actúan
    /// las acciones de rangos/permisos de la Fase 2). `None` (o 0 = nunca
    /// resolvió) → `Error{id: 0}` SIN red para esas acciones.
    pub target_cldbid: Option<u32>,
    /// Grupos de SERVER por nombre normalizado (D6) → sgid, desde el
    /// listado de la admin (`server_groups()`); lo usan
    /// `AddToServerGroup`/`RemoveFromServerGroup` para resolver `group`
    /// (nombre primero, fallback id numérico).
    pub group_ids: HashMap<String, u32>,
    /// Grupos de CANAL por nombre normalizado (D6) → cgid, desde el
    /// listado de la admin (`channel_groups()`); lo usa `SetChannelGroup`.
    pub channel_group_ids: HashMap<String, u32>,
    /// sgid del grupo SCRATCH del caso (`ScenarioCase::scratch_group`,
    /// creado y borrado por el runner); lo usa `SetGroupPermission`.
    pub scratch_sgid: Option<u32>,
}

/// Acción que una probe intenta con SU PROPIA conexión (4.2).
///
/// Los `path` son rutas de canal (`"Padre/Hijo"`) que el caller resolvió
/// antes en [`ActionCtx::channel_ids`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeAction {
    /// Cambiarse al canal (self-`clientmove`; contraseña → `cpw=`).
    JoinChannel {
        path: String,
        password: Option<String>,
    },
    /// Crear canal (`channelcreate`): raíz o subcanal; temporal o
    /// permanente. El caller impone el prefijo `[mcp-test]` en `name` (G5).
    CreateChannel {
        name: String,
        parent: Option<String>,
        permanent: bool,
    },
    /// Editar propiedades de canal (`channeledit`). `topic: None` → sin
    /// cambios que enviar (Error de construcción, no se viaja al server).
    EditChannel { path: String, topic: Option<String> },
    /// Borrar canal (`channeldelete force=0`: conservador — con ocupantes o
    /// subcanales el server responde 772 y NADA en cascada).
    DeleteChannel { path: String },
    /// Moverse a otro canal (self-`clientmove`, sin contraseña).
    MoveTo { path: String },
    /// Mensaje al canal donde está la probe (`sendtextmessage
    /// targetmode=1 target=<own_channel>`).
    SendChannelMessage { text: String },
    /// Pedir talk power — SE CALCULA, no se intenta: la petición real es un
    /// paquete de la capa de voz que este bot no envía. Veredicto:
    /// [`ProbeOutcome::Computed`] según `b_client_request_talk_power` de los
    /// grupos de la probe ([`ActionCtx::probe_perm_values`]).
    RequestTalkPower,
    /// Listar archivos del área de archivos del canal
    /// (`channelfilelist cid=… path=/`).
    ListFiles { path: String },
    /// Añadir la probe TARGET a un grupo de server (`servergroupaddclient
    /// sgid=… cldbid=<target>`). `group` acepta nombre exacto o id numérico
    /// (resuelto en [`ActionCtx::group_ids`]); sin target → `Error{id: 0}`
    /// sin red. F0: la denegación (2568) nombra la compuerta 202 o el poder
    /// 177 (semántica `>=`); re-asignar un grupo ya asignado responde 531.
    AddToServerGroup { group: String },
    /// Quitar a la probe TARGET de un grupo de server (`servergroupdelclient
    /// sgid=… cldbid=<target>`). Misma resolución y compuertas que
    /// [`ProbeAction::AddToServerGroup`].
    RemoveFromServerGroup { group: String },
    /// Ponerle un grupo de CANAL a la probe TARGET en un canal
    /// (`setclientchannelgroup cgid=… cid=… cldbid=<target>`). F0: compuerta
    /// 185 (`i_channel_group_member_add_power`).
    SetChannelGroup { group: String, path: String },
    /// Escribir UN permiso en la fila de DB de la probe TARGET
    /// (`clientaddperm cldbid=… permsid=… permvalue=… permnegated=0
    /// permskip=0`). El nombre se NORMALIZA (U+0332, D6) y NO se valida
    /// contra el catálogo (un desconocido responde 2562 — es el
    /// experimento). F0: compuerta 201/202, sin techo de valor observado.
    SetClientPermission { name: String, value: i64 },
    /// Escribir UN permiso en el grupo SCRATCH del caso (`servergroupaddperm
    /// sgid=<scratch> permsid=… permvalue=… permnegated=0 permskip=0`); sin
    /// `scratch_group` → `Error{id: 0}` sin red. F0: techo GLOBAL de valor =
    /// `i_permission_modify_power` del actor (2568/197).
    SetGroupPermission { name: String, value: i64 },
}

/// Resultado de una acción (compacto y legible para la IA, D10: Display EN).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// El server aceptó (p. ej. `"channel created cid=12"`, `"joined cid=4"`).
    Allowed { detail: String },
    /// 2568 con `failed_permid`: `perm` es el nombre resuelto vía
    /// `perm_names` (`None` si el id no está en la lista viva).
    Denied {
        perm: Option<String>,
        id: u32,
        msg: String,
    },
    /// Otro error del server (768 canal inexistente, 772 no vacío…) o de la
    /// conexión/estado (id 0).
    Error { id: u32, msg: String },
    /// Veredicto CALCULADO (hablar / pedir talk power), no intentado.
    Computed { allowed: bool, detail: String },
}

impl std::fmt::Display for ProbeOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProbeOutcome::Allowed { detail } => write!(f, "ALLOWED: {detail}"),
            ProbeOutcome::Denied {
                perm: Some(perm),
                id,
                msg,
            } => write!(f, "DENIED ({perm}): {msg} (error {id})"),
            ProbeOutcome::Denied {
                perm: None,
                id,
                msg,
            } => write!(f, "DENIED (unknown perm): {msg} (error {id})"),
            ProbeOutcome::Error { id, msg } => write!(f, "ERROR ({id}): {msg}"),
            ProbeOutcome::Computed {
                allowed: true,
                detail,
            } => {
                write!(f, "COMPUTED ALLOWED: {detail}")
            }
            ProbeOutcome::Computed {
                allowed: false,
                detail,
            } => {
                write!(f, "COMPUTED DENIED: {detail}")
            }
        }
    }
}

/// Ejecuta UNA acción por la conexión propia de la probe y devuelve el
/// veredicto. Nunca falla: los errores del cable/capa son parte del outcome
/// (eso ES el experimento de permisos).
///
/// Ver la doc del módulo para lo que el caller DEBE hacer (nombres
/// `[mcp-test]`, `track_channel` del cid creado).
pub async fn run_action(probe: &Probe, action: &ProbeAction, ctx: &ActionCtx) -> ProbeOutcome {
    if let ProbeAction::RequestTalkPower = action {
        return computed_request_talk_power(ctx);
    }
    match build_command(action, ctx) {
        Ok(cmd) => map_outcome(action, probe.exec(&cmd).await, ctx),
        Err(why) => ProbeOutcome::Error { id: 0, msg: why },
    }
}

/// Tabla para 4.3: ejecuta las acciones EN SERIE (la conexión de la probe es
/// serie, D8) y devuelve pares acción → veredicto en el mismo orden.
pub async fn run_actions(
    probe: &Probe,
    actions: &[ProbeAction],
    ctx: &ActionCtx,
) -> Vec<(ProbeAction, ProbeOutcome)> {
    let mut rows = Vec::with_capacity(actions.len());
    for action in actions {
        rows.push((action.clone(), run_action(probe, action, ctx).await));
    }
    rows
}

/// "Hablar" SE CALCULA (plan 4.2): talk power de la probe (máximo de
/// `i_client_talk_power` sobre SUS grupos, vía admin) vs
/// `i_channel_needed_talk_power` del canal (ausente = 0). No se envía audio.
///
/// Los grupos de la probe se leen de la vista de clientes de la admin por su
/// uid (`probe.uid`); si la probe no está visible (ya desconectada) se
/// calcula con 0 grupos (talk power 0).
///
/// # Errors
/// [`ApiError`] de las lecturas de la admin (`channels`, `clients`,
/// `permissions`).
pub async fn compute_speak(
    api: &impl ServerApi,
    probe: &Probe,
    channel_path: &str,
) -> Result<ProbeOutcome, ApiError> {
    let cid = resolve_channel(api, &ChannelRef::Path(channel_path.to_owned()))
        .await
        .map_err(|e| match e {
            crate::resolve::ResolveError::Api(api_err) => api_err,
            other => ApiError::InvalidInput(other.to_string()),
        })?;
    compute_speak_by_cid(api, &probe.uid, cid).await
}

/// Núcleo del cálculo de hablar (unit-testeable sin [`Probe`], que no tiene
/// constructor público por diseño): cid YA resuelto y uid de la probe.
async fn compute_speak_by_cid(
    api: &impl ServerApi,
    probe_uid: &str,
    cid: u32,
) -> Result<ProbeOutcome, ApiError> {
    let groups = api
        .clients()
        .await?
        .into_iter()
        .find(|c| c.uid.as_deref() == Some(probe_uid))
        .map(|c| c.server_groups)
        .unwrap_or_default();
    let talk = max_group_perm(api, &groups, "i_client_talk_power").await?;
    let needed = api
        .permissions(&PermTarget::Channel { cid })
        .await?
        .into_iter()
        .find(|e| e.name == "i_channel_needed_talk_power")
        .map(|e| e.value.raw())
        .unwrap_or(0);
    let detail = format!("talk power {talk} vs needed {needed} in cid {cid}");
    let allowed = talk >= needed;
    Ok(ProbeOutcome::Computed {
        allowed,
        detail: if allowed {
            format!("{detail}: speak computed allowed (no audio sent)")
        } else {
            format!("{detail}: speak computed denied (no audio sent)")
        },
    })
}

/// Máximo valor de UN permiso entre los grupos de server dados (los negados
/// no cuentan; sin asignación en ninguno → 0). Es la pieza que 4.3/Fase 5
/// usa también para llenar [`ActionCtx::probe_perm_values`].
///
/// # Errors
/// [`ApiError`] de `permissions(ServerGroup)`.
pub async fn max_group_perm(
    api: &impl ServerApi,
    sgids: &[u32],
    perm: &str,
) -> Result<i64, ApiError> {
    let mut max = 0i64;
    for sgid in sgids {
        for entry in api
            .permissions(&PermTarget::ServerGroup { sgid: *sgid })
            .await?
        {
            if entry.name == perm && !entry.negated {
                max = max.max(entry.value.raw());
            }
        }
    }
    Ok(max)
}

// ---------------------------------------------------------------------------
// Split puro: build_command (acción+ctx → comando) y map_outcome (respuesta
// → veredicto). Sin conexión, sin async: unit tests con partes literales.
// ---------------------------------------------------------------------------

/// Traduce la acción a comando crudo (los ids ya resueltos en `ctx`).
///
/// # Errors
/// `Err(motivo)` cuando NO hay comando que enviar: ruta sin resolver en
/// `ctx.channel_ids` (`"unresolved path …"`), `own_clid`/`own_channel`
/// desconocidos (self-move y mensaje de canal), o `EditChannel` sin `topic`
/// (nada que editar). `run_action` lo convierte en `Error{id: 0, msg}`.
fn build_command(action: &ProbeAction, ctx: &ActionCtx) -> Result<CommandBuilder, String> {
    Ok(match action {
        ProbeAction::JoinChannel { path, password } => {
            let cid = resolve_cid(ctx, path)?;
            let clid = resolve_clid(ctx)?;
            let mut cmd = CommandBuilder::new("clientmove")
                .arg("clid", clid)
                .arg("cid", cid);
            if let Some(pw) = password {
                cmd = cmd.arg("cpw", pw.clone());
            }
            cmd
        }
        ProbeAction::MoveTo { path } => CommandBuilder::new("clientmove")
            .arg("clid", resolve_clid(ctx)?)
            .arg("cid", resolve_cid(ctx, path)?),
        ProbeAction::CreateChannel {
            name,
            parent,
            permanent,
        } => {
            let mut cmd = CommandBuilder::new("channelcreate").arg("channel_name", name.clone());
            if let Some(parent) = parent {
                cmd = cmd.arg("cpid", resolve_cid(ctx, parent)?);
            }
            // El tipo se envía tal cual (flags mutuamente excluyentes): el
            // server decide si el caller tiene b_channel_create_{permanent,
            // temporary}; un invitado normalmente solo puede temporales.
            if *permanent {
                cmd.arg("channel_flag_permanent", 1)
            } else {
                cmd.arg("channel_flag_temporary", 1)
            }
        }
        ProbeAction::EditChannel { path, topic } => {
            let cid = resolve_cid(ctx, path)?;
            let Some(topic) = topic else {
                return Err(format!(
                    "nothing to edit in cid {cid} (EditChannel with topic=None carries no \
                     property to send)"
                ));
            };
            CommandBuilder::new("channeledit")
                .arg("cid", cid)
                .arg("channel_topic", topic.clone())
        }
        ProbeAction::DeleteChannel { path } => CommandBuilder::new("channeldelete")
            .arg("cid", resolve_cid(ctx, path)?)
            .arg("force", 0),
        ProbeAction::SendChannelMessage { text } => {
            let Some(cid) = ctx.own_channel else {
                return Err(
                    "probe channel unknown: set ActionCtx.own_channel from the probe's own Book \
                     before SendChannelMessage"
                        .to_owned(),
                );
            };
            CommandBuilder::new("sendtextmessage")
                .arg("targetmode", 1)
                .arg("target", cid)
                .arg("msg", text.clone())
        }
        ProbeAction::ListFiles { path } => CommandBuilder::new("channelfilelist")
            .arg("cid", resolve_cid(ctx, path)?)
            .arg("path", "/"),
        ProbeAction::AddToServerGroup { group } => {
            let cldbid = resolve_target_cldbid(ctx)?;
            let sgid = resolve_group_id(&ctx.group_ids, group)?;
            CommandBuilder::new("servergroupaddclient")
                .arg("sgid", sgid)
                .arg("cldbid", cldbid)
        }
        ProbeAction::RemoveFromServerGroup { group } => {
            let cldbid = resolve_target_cldbid(ctx)?;
            let sgid = resolve_group_id(&ctx.group_ids, group)?;
            CommandBuilder::new("servergroupdelclient")
                .arg("sgid", sgid)
                .arg("cldbid", cldbid)
        }
        ProbeAction::SetChannelGroup { group, path } => {
            let cgid = resolve_group_id(&ctx.channel_group_ids, group)?;
            let cid = resolve_cid(ctx, path)?;
            let cldbid = resolve_target_cldbid(ctx)?;
            CommandBuilder::new("setclientchannelgroup")
                .arg("cgid", cgid)
                .arg("cid", cid)
                .arg("cldbid", cldbid)
        }
        ProbeAction::SetClientPermission { name, value } => {
            let cldbid = resolve_target_cldbid(ctx)?;
            CommandBuilder::new("clientaddperm")
                .arg("cldbid", cldbid)
                .arg("permsid", Catalog::normalize(name))
                .arg("permvalue", *value)
                .arg("permnegated", 0)
                .arg("permskip", 0)
        }
        ProbeAction::SetGroupPermission { name, value } => {
            let sgid = resolve_scratch_sgid(ctx)?;
            CommandBuilder::new("servergroupaddperm")
                .arg("sgid", sgid)
                .arg("permsid", Catalog::normalize(name))
                .arg("permvalue", *value)
                .arg("permnegated", 0)
                .arg("permskip", 0)
        }
        // RequestTalkPower NO llega aquí: run_action lo resuelve como
        // Computed antes de construir comando (ver computed_request_talk_power).
        ProbeAction::RequestTalkPower => {
            return Err("RequestTalkPower is computed, not attempted".to_owned());
        }
    })
}

/// cid de una ruta resuelta; ausente → motivo claro para el caller.
fn resolve_cid(ctx: &ActionCtx, path: &str) -> Result<u32, String> {
    ctx.channel_ids.get(path).copied().ok_or_else(|| {
        format!(
            "unresolved path '{path}': the caller must resolve channel paths via the admin \
             (channels()) and fill ActionCtx.channel_ids first"
        )
    })
}

/// clid propio de la probe (para self-`clientmove`); sin él el server
/// DESCONECTA al cliente (hallazgo live) → no se envía nada.
fn resolve_clid(ctx: &ActionCtx) -> Result<u32, String> {
    ctx.own_clid.ok_or_else(|| {
        "probe clid unknown: set ActionCtx.own_clid (e.g. from ProbeManager::live_probes()) \
         before JoinChannel/MoveTo — clientmove without clid gets the probe disconnected"
            .to_owned()
    })
}

/// cldbid de la probe TARGET (acciones de rangos/permisos de la Fase 2);
/// ausente o 0 (nunca resolvió) → motivo claro para `Error{id: 0}` SIN red.
fn resolve_target_cldbid(ctx: &ActionCtx) -> Result<u32, String> {
    match ctx.target_cldbid {
        None => Err(
            "case has no target; add ScenarioCase.target (a second throwaway probe the \
             rank/permission actions act upon)"
                .to_owned(),
        ),
        Some(0) => Err(
            "target probe never resolved a cldbid (0): cannot act on it — the case needs a \
             target that connected"
                .to_owned(),
        ),
        Some(cldbid) => Ok(cldbid),
    }
}

/// sgid del grupo SCRATCH del caso (`SetGroupPermission`); ausente → motivo
/// claro para `Error{id: 0}` SIN red.
fn resolve_scratch_sgid(ctx: &ActionCtx) -> Result<u32, String> {
    ctx.scratch_sgid.ok_or_else(|| {
        "case has no scratch_group; add ScenarioCase.scratch_group (the runner creates and \
         deletes a temporary group for SetGroupPermission)"
            .to_owned()
    })
}

/// sgid/cgid de una referencia de grupo (`nombre exacto` o id numérico; el
/// nombre se normaliza U+0332, D6, antes de mirar el mapa del ctx). Sin
/// correspondencia → motivo para `Error{id: 0}` SIN tocar la red: el caller
/// DEBE llenar `ActionCtx.group_ids`/`channel_group_ids` desde los listados
/// de la admin.
fn resolve_group_id(ids: &HashMap<String, u32>, group: &str) -> Result<u32, String> {
    let key = Catalog::normalize(group);
    if let Some(id) = ids.get(&key) {
        return Ok(*id);
    }
    if let Ok(id) = group.trim().parse::<u32>() {
        return Ok(id);
    }
    Err(format!(
        "unresolved group '{group}': the caller must resolve group names against the admin \
         listings (server_groups()/channel_groups()) and fill ActionCtx.group_ids / \
         channel_group_ids first"
    ))
}

/// sgid/cgid de un grupo para el DETALLE de éxito (la resolución real ya
/// pasó en `build_command`; aquí sólo se recupera el id para la fila).
fn group_display(ids: &HashMap<String, u32>, group: &str) -> String {
    ids.get(&Catalog::normalize(group))
        .map(|id| id.to_string())
        .unwrap_or_else(|| group.to_owned())
}

/// cldbid del target para el DETALLE de éxito.
fn cldbid_display(ctx: &ActionCtx) -> String {
    ctx.target_cldbid
        .map(|cldbid| cldbid.to_string())
        .unwrap_or_else(|| "?".to_owned())
}

/// Veredicto `Computed` de pedir talk power (puro): ¿tiene la probe
/// `b_client_request_talk_power` en sus grupos? La petición REAL es un
/// paquete de la capa de voz que este bot no envía (documentado en la
/// variante).
fn computed_request_talk_power(ctx: &ActionCtx) -> ProbeOutcome {
    let value = ctx
        .probe_perm_values
        .get("b_client_request_talk_power")
        .copied()
        .unwrap_or(0);
    let allowed = value >= 1;
    ProbeOutcome::Computed {
        allowed,
        detail: format!(
            "b_client_request_talk_power={value} on probe groups; the real request is a \
             voice-layer packet this bot never sends"
        ),
    }
}

/// Veredicto crudo → outcome (puro; la parte impura —el viaje— es `exec`).
fn map_outcome(
    action: &ProbeAction,
    result: Result<Vec<Part>, ProbeError>,
    ctx: &ActionCtx,
) -> ProbeOutcome {
    match result {
        Ok(parts) => allowed_outcome(action, &parts, ctx),
        Err(err) => error_outcome(err, ctx),
    }
}

/// Mapeo de errores del cable (tabla en la doc del módulo).
fn error_outcome(err: ProbeError, ctx: &ActionCtx) -> ProbeOutcome {
    match err {
        ProbeError::Api(ApiError::Server(TsError::InsufficientPermissions {
            failed_permid,
            msg,
            ..
        })) => ProbeOutcome::Denied {
            perm: failed_permid.and_then(|id| ctx.perm_names.get(&id).cloned()),
            id: ERR_PERMISSIONS,
            msg,
        },
        ProbeError::Api(ApiError::Server(other)) => ProbeOutcome::Error {
            id: other.raw_id().unwrap_or(0),
            msg: other.to_string(),
        },
        // Connect/State/Guard4 no salen de `exec` (defensivo; mensaje legible).
        other => ProbeOutcome::Error {
            id: 0,
            msg: other.to_string(),
        },
    }
}

/// Éxito del server → detalle por acción (incluye los ids útiles).
fn allowed_outcome(action: &ProbeAction, parts: &[Part], ctx: &ActionCtx) -> ProbeOutcome {
    let allowed = |detail: String| ProbeOutcome::Allowed { detail };
    match action {
        ProbeAction::CreateChannel { .. } => {
            // El cid nuevo llega en notifychannelcreated (parte de la misma
            // respuesta). Sin esa parte: éxito sin cid = inconsistencia.
            parts
                .iter()
                .find_map(|p| p.get("cid").and_then(|v| v.parse::<u32>().ok()))
                .map(|cid| allowed(format!("channel created cid={cid}")))
                .unwrap_or_else(|| ProbeOutcome::Error {
                    id: 0,
                    msg: "channelcreate accepted but no cid arrived (notifychannelcreated \
                          missing)"
                        .to_owned(),
                })
        }
        ProbeAction::JoinChannel { path, .. } => match ctx.channel_ids.get(path) {
            Some(cid) => allowed(format!("joined cid={cid}")),
            None => allowed("joined".to_owned()),
        },
        ProbeAction::MoveTo { path } => match ctx.channel_ids.get(path) {
            Some(cid) => allowed(format!("moved to cid={cid}")),
            None => allowed("moved".to_owned()),
        },
        ProbeAction::EditChannel { path, topic } => {
            let topic_note = match topic {
                Some(t) => format!(" topic='{t}'"),
                None => String::new(),
            };
            match ctx.channel_ids.get(path) {
                Some(cid) => allowed(format!("edited cid={cid}{topic_note}")),
                None => allowed(format!("edited{topic_note}")),
            }
        }
        ProbeAction::DeleteChannel { path } => match ctx.channel_ids.get(path) {
            Some(cid) => allowed(format!("deleted cid={cid}")),
            None => allowed("deleted".to_owned()),
        },
        ProbeAction::SendChannelMessage { .. } => match ctx.own_channel {
            Some(cid) => allowed(format!("channel message sent to cid={cid}")),
            None => allowed("channel message sent".to_owned()),
        },
        ProbeAction::ListFiles { path } => {
            // Cada entrada del listado es una parte con name=/size=/type=;
            // el detalle lleva el CONTEO (los nombres pueden traer texto del
            // server — untrusted en la capa tool, no aquí).
            let entries = parts.iter().filter(|p| p.get("name").is_some()).count();
            match ctx.channel_ids.get(path) {
                Some(cid) => allowed(format!("listed {entries} file entries in cid={cid}")),
                None => allowed(format!("listed {entries} file entries")),
            }
        }
        // Acciones de rangos/permisos (Fase 2): la resolución ya pasó en
        // build_command (sólo llegan aquí tras un servergroupaddclient/del
        // aceptado); los helpers de display sólo RECUPERAN los ids para la
        // fila, con el raw como respaldo.
        ProbeAction::AddToServerGroup { group } => allowed(format!(
            "added sgid={} to cldbid={}",
            group_display(&ctx.group_ids, group),
            cldbid_display(ctx)
        )),
        ProbeAction::RemoveFromServerGroup { group } => allowed(format!(
            "removed sgid={} from cldbid={}",
            group_display(&ctx.group_ids, group),
            cldbid_display(ctx)
        )),
        ProbeAction::SetChannelGroup { group, path } => {
            let cid_note = match ctx.channel_ids.get(path) {
                Some(cid) => format!("cid={cid} "),
                None => String::new(),
            };
            allowed(format!(
                "set channel group cgid={} {cid_note}for cldbid={}",
                group_display(&ctx.channel_group_ids, group),
                cldbid_display(ctx)
            ))
        }
        ProbeAction::SetClientPermission { name, value } => allowed(format!(
            "set client perm '{}'={} on cldbid={}",
            Catalog::normalize(name),
            value,
            cldbid_display(ctx)
        )),
        ProbeAction::SetGroupPermission { name, value } => allowed(format!(
            "set group perm '{}'={} on sgid={}",
            Catalog::normalize(name),
            value,
            ctx.scratch_sgid
                .map(|sgid| sgid.to_string())
                .unwrap_or_else(|| "?".to_owned())
        )),
        // Alcanjable solo vía run_action/build_command directo; el computed
        // vive en computed_request_talk_power.
        ProbeAction::RequestTalkPower => ProbeOutcome::Error {
            id: 0,
            msg: "RequestTalkPower is computed, not attempted".to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeServer;
    use crate::model::{Channel, ChannelProps, ClientRef, Group, GroupKind, PermEntry, PermValue};

    // ---- Helpers ----

    fn ctx_of(
        paths: &[(&str, u32)],
        own: Option<u32>,
        clid: Option<u32>,
        perm_names: &[(u32, &str)],
    ) -> ActionCtx {
        ActionCtx {
            perm_names: perm_names
                .iter()
                .map(|(id, name)| (*id, (*name).to_owned()))
                .collect(),
            channel_ids: paths
                .iter()
                .map(|(p, cid)| ((*p).to_owned(), *cid))
                .collect(),
            own_channel: own,
            own_clid: clid,
            probe_perm_values: HashMap::new(),
            // Campos de la Fase 2 (target/grupos/scratch): default = None y
            // sin ids; los tests que los usan los rellenan a mano.
            ..ActionCtx::default()
        }
    }

    fn part(fields: &[(&str, &str)]) -> Part {
        Part {
            fields: fields
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            flags: Vec::new(),
        }
    }

    fn denied(failed_permid: Option<u32>) -> ProbeError {
        ProbeError::Api(ApiError::Server(TsError::from_parts(
            2568,
            "insufficient client permissions",
            failed_permid,
            None,
        )))
    }

    // ---- build_command ----

    #[test]
    fn build_join_con_password() {
        let ctx = ctx_of(&[("Default", 4)], None, Some(7), &[]);
        let cmd = build_command(
            &ProbeAction::JoinChannel {
                path: "Default".into(),
                password: Some("secret".into()),
            },
            &ctx,
        )
        .expect("comando");
        assert_eq!(cmd.to_line(), "clientmove clid=7 cid=4 cpw=secret");
    }

    #[test]
    fn build_join_sin_password_y_move() {
        let ctx = ctx_of(&[("Lobby", 9)], None, Some(7), &[]);
        let join = build_command(
            &ProbeAction::JoinChannel {
                path: "Lobby".into(),
                password: None,
            },
            &ctx,
        )
        .expect("comando");
        assert_eq!(join.to_line(), "clientmove clid=7 cid=9");
        let move_to = build_command(
            &ProbeAction::MoveTo {
                path: "Lobby".into(),
            },
            &ctx,
        )
        .expect("comando");
        assert_eq!(move_to.to_line(), "clientmove clid=7 cid=9");
    }

    #[test]
    fn build_create_temporal_raiz_y_permanente_con_padre() {
        let ctx = ctx_of(&[("[mcp-test] root", 6)], None, None, &[]);
        let temp = build_command(
            &ProbeAction::CreateChannel {
                name: "[mcp-test] act-ch".into(),
                parent: None,
                permanent: false,
            },
            &ctx,
        )
        .expect("comando");
        assert_eq!(
            temp.to_line(),
            "channelcreate channel_name=[mcp-test]\\sact-ch channel_flag_temporary=1"
        );
        let perm = build_command(
            &ProbeAction::CreateChannel {
                name: "[mcp-test] sub".into(),
                parent: Some("[mcp-test] root".into()),
                permanent: true,
            },
            &ctx,
        )
        .expect("comando");
        assert_eq!(
            perm.to_line(),
            "channelcreate channel_name=[mcp-test]\\ssub cpid=6 channel_flag_permanent=1"
        );
    }

    #[test]
    fn build_edit_delete_y_archivos() {
        let ctx = ctx_of(&[("[mcp-test] ch", 7)], None, None, &[]);
        let edit = build_command(
            &ProbeAction::EditChannel {
                path: "[mcp-test] ch".into(),
                topic: Some("[mcp-test] tema".into()),
            },
            &ctx,
        )
        .expect("comando");
        assert_eq!(
            edit.to_line(),
            "channeledit cid=7 channel_topic=[mcp-test]\\stema"
        );
        let del = build_command(
            &ProbeAction::DeleteChannel {
                path: "[mcp-test] ch".into(),
            },
            &ctx,
        )
        .expect("comando");
        assert_eq!(del.to_line(), "channeldelete cid=7 force=0");
        let files = build_command(
            &ProbeAction::ListFiles {
                path: "[mcp-test] ch".into(),
            },
            &ctx,
        )
        .expect("comando");
        assert_eq!(files.to_line(), "channelfilelist cid=7 path=\\/");
    }

    #[test]
    fn build_mensaje_de_canal_usa_own_channel() {
        let ctx = ctx_of(&[], Some(4), None, &[]);
        let cmd = build_command(
            &ProbeAction::SendChannelMessage {
                text: "hola mundo".into(),
            },
            &ctx,
        )
        .expect("comando");
        assert_eq!(
            cmd.to_line(),
            "sendtextmessage targetmode=1 target=4 msg=hola\\smundo"
        );
    }

    #[test]
    fn build_rechaza_ruta_sin_resolver_y_editar_vacio() {
        let ctx = ctx_of(&[], None, None, &[]);
        let err = build_command(
            &ProbeAction::JoinChannel {
                path: "Fantasma".into(),
                password: None,
            },
            &ctx,
        )
        .expect_err("ruta sin resolver");
        assert!(err.contains("unresolved path 'Fantasma'"), "got: {err}");

        let err = build_command(
            &ProbeAction::EditChannel {
                path: "X".into(),
                topic: None,
            },
            &ctx_of(&[("X", 1)], None, None, &[]),
        )
        .expect_err("sin topic no hay comando");
        assert!(err.contains("nothing to edit"), "got: {err}");

        let err = build_command(
            &ProbeAction::SendChannelMessage { text: "x".into() },
            &ctx_of(&[], None, None, &[]),
        )
        .expect_err("sin own_channel");
        assert!(err.contains("own_channel"), "got: {err}");

        // clientmove SIN clid no se construye (el server desconecta al
        // probe — hallazgo live de esta tarea).
        let err = build_command(
            &ProbeAction::MoveTo {
                path: "Lobby".into(),
            },
            &ctx_of(&[("Lobby", 9)], None, None, &[]),
        )
        .expect_err("sin own_clid");
        assert!(err.contains("own_clid"), "got: {err}");
    }

    // ---- map_outcome: Denied / Error / Allowed ----

    #[test]
    fn denied_2568_resuelve_el_nombre_del_permiso() {
        // Línea real (caps I): error id=2568 … failed_permid=83 →
        // i_channel_max_depth (permissionlist D1).
        let ctx = ctx_of(&[], None, None, &[(83, "i_channel_max_depth")]);
        let outcome = map_outcome(
            &ProbeAction::CreateChannel {
                name: "[mcp-test] x".into(),
                parent: None,
                permanent: false,
            },
            Err(denied(Some(83))),
            &ctx,
        );
        assert_eq!(
            outcome,
            ProbeOutcome::Denied {
                perm: Some("i_channel_max_depth".to_owned()),
                id: 2568,
                msg: "insufficient client permissions".to_owned(),
            }
        );
        // Display compacto EN con el nombre resuelto (para la IA).
        let rendered = outcome.to_string();
        assert!(rendered.contains("DENIED"), "got: {rendered}");
        assert!(rendered.contains("i_channel_max_depth"), "got: {rendered}");
    }

    #[test]
    fn denied_2568_con_permid_desconocido_da_perm_none() {
        let ctx = ctx_of(&[], None, None, &[]);
        let outcome = map_outcome(
            &ProbeAction::DeleteChannel { path: "x".into() },
            Err(denied(Some(999_999))),
            &ctx,
        );
        assert_eq!(
            outcome,
            ProbeOutcome::Denied {
                perm: None,
                id: 2568,
                msg: "insufficient client permissions".to_owned(),
            }
        );
        assert!(
            outcome.to_string().contains("unknown perm"),
            "got: {}",
            outcome
        );
    }

    #[test]
    fn otros_errores_del_server_son_error_con_su_id() {
        let ctx = ctx_of(&[], None, None, &[]);
        // 768 invalid channelID (Errors.csv 0x0300).
        let outcome = map_outcome(
            &ProbeAction::JoinChannel {
                path: "x".into(),
                password: None,
            },
            Err(ProbeError::Api(ApiError::Server(TsError::from_parts(
                768,
                "invalid channelID",
                None,
                None,
            )))),
            &ctx,
        );
        assert_eq!(
            outcome,
            ProbeOutcome::Error {
                id: 768,
                msg: "command error (id 768): invalid channelID".to_owned(),
            }
        );
        // Connect/State (sin id de server) → id 0.
        let outcome = map_outcome(
            &ProbeAction::MoveTo { path: "x".into() },
            Err(ProbeError::State("book error".to_owned())),
            &ctx,
        );
        assert_eq!(
            outcome,
            ProbeOutcome::Error {
                id: 0,
                msg: "probe state error: book error".to_owned(),
            }
        );
    }

    #[test]
    fn allowed_create_extrae_el_cid_de_notifychannelcreated() {
        // Respuesta real de un channelcreate OK (caps A): la parte trae cid.
        let ctx = ctx_of(&[], None, None, &[]);
        let outcome = map_outcome(
            &ProbeAction::CreateChannel {
                name: "[mcp-test] x".into(),
                parent: None,
                permanent: false,
            },
            Ok(vec![part(&[
                ("cid", "12"),
                ("channel_name", "[mcp-test] x"),
            ])]),
            &ctx,
        );
        assert_eq!(
            outcome,
            ProbeOutcome::Allowed {
                detail: "channel created cid=12".to_owned(),
            }
        );
    }

    #[test]
    fn allowed_create_sin_cid_es_inconsistencia() {
        let ctx = ctx_of(&[], None, None, &[]);
        let outcome = map_outcome(
            &ProbeAction::CreateChannel {
                name: "[mcp-test] x".into(),
                parent: None,
                permanent: false,
            },
            Ok(vec![]),
            &ctx,
        );
        assert!(
            matches!(&outcome, ProbeOutcome::Error { id: 0, msg } if msg.contains("no cid")),
            "got: {outcome:?}"
        );
    }

    #[test]
    fn allowed_de_las_demas_acciones_lleva_el_cid_resuelto() {
        let ctx = ctx_of(&[("Lobby", 9)], Some(9), Some(7), &[]);
        let joined = map_outcome(
            &ProbeAction::JoinChannel {
                path: "Lobby".into(),
                password: None,
            },
            Ok(vec![]),
            &ctx,
        );
        assert_eq!(
            joined,
            ProbeOutcome::Allowed {
                detail: "joined cid=9".to_owned(),
            }
        );
        let listed = map_outcome(
            &ProbeAction::ListFiles {
                path: "Lobby".into(),
            },
            Ok(vec![
                part(&[("name", "a.txt"), ("size", "10"), ("type", "0")]),
                part(&[("name", "b.txt"), ("size", "3"), ("type", "0")]),
            ]),
            &ctx,
        );
        assert_eq!(
            listed,
            ProbeOutcome::Allowed {
                detail: "listed 2 file entries in cid=9".to_owned(),
            }
        );
    }

    // ---- computed: RequestTalkPower ----

    #[test]
    fn request_talk_power_se_calcula_del_grupo() {
        let mut ctx = ctx_of(&[], None, None, &[]);
        ctx.probe_perm_values
            .insert("b_client_request_talk_power".to_owned(), 1);
        let outcome = computed_request_talk_power(&ctx);
        assert!(
            matches!(&outcome, ProbeOutcome::Computed { allowed: true, .. }),
            "got: {outcome:?}"
        );
        let detail = match &outcome {
            ProbeOutcome::Computed { detail, .. } => detail.clone(),
            _ => unreachable!(),
        };
        assert!(detail.contains("voice-layer"), "got: {detail}");

        ctx.probe_perm_values.clear();
        let outcome = computed_request_talk_power(&ctx);
        assert!(
            matches!(&outcome, ProbeOutcome::Computed { allowed: false, .. }),
            "sin el permiso → denied: {outcome:?}"
        );
    }

    // ---- compute_speak (núcleo) con FakeServer ----

    fn entry(name: &str, value: i64) -> PermEntry {
        PermEntry {
            name: name.to_owned(),
            id: None,
            value: PermValue::Int(value),
            negated: false,
            skip: false,
        }
    }

    fn probe_client(groups: Vec<u32>) -> ClientRef {
        ClientRef {
            cldbid: 7,
            clid: Some(7),
            nickname: "[mcp-test] (TESTER-ut)".to_owned(),
            uid: Some("fakeuid_probe==".to_owned()),
            server_groups: groups,
            channel_group: None,
            channel: Some(1),
        }
    }

    /// Caso permitido: el grupo del probe trae talk power 75, el canal pide
    /// 10 → Computed allowed.
    #[tokio::test]
    async fn speak_calculado_permitido() {
        let server = FakeServer::new();
        server
            .add_group(Group {
                kind: GroupKind::Server,
                id: 20,
                name: "[mcp-test] vip".to_owned(),
                type_: Some(1),
            })
            .set_perms(
                PermTarget::ServerGroup { sgid: 20 },
                vec![entry("i_client_talk_power", 75)],
            )
            .set_perms(
                PermTarget::Channel { cid: 1 },
                vec![entry("i_channel_needed_talk_power", 10)],
            )
            .add_client(probe_client(vec![20]));
        let outcome = compute_speak_by_cid(&server, "fakeuid_probe==", 1)
            .await
            .expect("cálculo");
        assert!(
            matches!(&outcome, ProbeOutcome::Computed { allowed: true, detail }
                if detail.contains("talk power 75 vs needed 10")),
            "got: {outcome:?}"
        );
    }

    /// Caso denegado: probe sin talk power (grupo sin el permiso → 0) vs
    /// canal que pide 10 → Computed denied.
    #[tokio::test]
    async fn speak_calculado_denegado() {
        let server = FakeServer::new();
        server
            .set_perms(
                PermTarget::Channel { cid: 1 },
                vec![entry("i_channel_needed_talk_power", 10)],
            )
            .add_client(probe_client(vec![11])); // Guest sin i_client_talk_power
        let outcome = compute_speak_by_cid(&server, "fakeuid_probe==", 1)
            .await
            .expect("cálculo");
        assert!(
            matches!(&outcome, ProbeOutcome::Computed { allowed: false, detail }
                if detail.contains("talk power 0 vs needed 10")),
            "got: {outcome:?}"
        );
    }

    /// Sin permisos por ningún lado → needed 0 y talk 0 → 0 >= 0 permitido.
    #[tokio::test]
    async fn speak_sin_permisos_defaults_a_cero_y_permite() {
        let server = FakeServer::new();
        server.add_client(probe_client(vec![11]));
        let outcome = compute_speak_by_cid(&server, "fakeuid_probe==", 1)
            .await
            .expect("cálculo");
        assert!(
            matches!(&outcome, ProbeOutcome::Computed { allowed: true, detail }
                if detail.contains("talk power 0 vs needed 0")),
            "got: {outcome:?}"
        );
    }

    /// Probe no visible (ya desconectada) → 0 grupos → talk 0; con needed 0
    /// sigue permitido (el veredicto honesto para el caller es el detalle).
    #[tokio::test]
    async fn speak_probe_invisible_defaults_a_cero_grupos() {
        let server = FakeServer::new();
        server
            .add_group(Group {
                kind: GroupKind::Server,
                id: 20,
                name: "[mcp-test] vip".to_owned(),
                type_: Some(1),
            })
            .set_perms(
                PermTarget::ServerGroup { sgid: 20 },
                vec![entry("i_client_talk_power", 75)],
            );
        let outcome = compute_speak_by_cid(&server, "uid-de-otro==", 1)
            .await
            .expect("cálculo");
        assert!(
            matches!(&outcome, ProbeOutcome::Computed { allowed: true, .. }),
            "sin grupos: 0 vs needed 0 → permitido: {outcome:?}"
        );
    }

    /// Guarda-contrato: el canal consultado por nombre resuelve al cid del
    /// árbol (compute_speak resuelve la ruta ANTES de calcular).
    #[tokio::test]
    async fn speak_resuelve_la_ruta_del_canal() {
        let server = FakeServer::new();
        let cid = server
            .create_channel("[mcp-test] speak", None, &ChannelProps::default())
            .await
            .expect("canal");
        server.set_perms(
            PermTarget::Channel { cid },
            vec![entry("i_channel_needed_talk_power", 5)],
        );
        server.add_client(probe_client(vec![11]));
        // Por ruta: Default Channel → cid 1 (sin needed → permitido);
        // "[mcp-test] speak" → cid nuevo (needed 5, talk 0 → denegado).
        let outcome = compute_speak_by_cid(&server, "fakeuid_probe==", cid)
            .await
            .expect("cálculo");
        assert!(
            matches!(&outcome, ProbeOutcome::Computed { allowed: false, .. }),
            "got: {outcome:?}"
        );
        let default_cid = server.default_cid().expect("canal por defecto");
        let outcome = compute_speak_by_cid(&server, "fakeuid_probe==", default_cid)
            .await
            .expect("cálculo");
        assert!(
            matches!(&outcome, ProbeOutcome::Computed { allowed: true, .. }),
            "got: {outcome:?}"
        );
    }

    /// Smoke de tipos: el árbol de canales del fake sigue siendo
    /// [`Channel`] (el núcleo no depende de nada más que de `ServerApi`).
    #[test]
    fn tipos_del_modelo_fluyen_por_el_ctx() {
        let mut ctx = ActionCtx::default();
        ctx.channel_ids.insert("[mcp-test] ch".to_owned(), 7);
        let channel = Channel {
            cid: 7,
            parent: None,
            order: None,
            name: "[mcp-test] ch".to_owned(),
            props: ChannelProps::default(),
        };
        assert_eq!(ctx.channel_ids.get(&channel.name), Some(&channel.cid));
        assert_eq!(
            ctx,
            ActionCtx {
                channel_ids: ctx.channel_ids.clone(),
                ..ActionCtx::default()
            }
        );
    }

    // ---- Fase 2: rangos/permisos sobre target/scratch ----

    /// Contexto con los ids de la Fase 2 (target, grupos, scratch).
    fn ctx_fase2() -> ActionCtx {
        let mut ctx = ctx_of(&[("Lobby", 9)], None, None, &[]);
        ctx.target_cldbid = Some(5);
        ctx.group_ids.insert("Miembros".to_owned(), 12);
        ctx.channel_group_ids.insert("Nuevo".to_owned(), 8);
        ctx.scratch_sgid = Some(384);
        ctx
    }

    /// Comandos EXACTOS de las tres acciones de rangos: resolución por
    /// nombre (`Miembros` → 12), por id numérico (`"12"` sin mapa) y la
    /// ruta del canal (`Lobby` → 9).
    #[test]
    fn build_rangos_resuelven_grupo_y_target() {
        let ctx = ctx_fase2();
        let add = build_command(
            &ProbeAction::AddToServerGroup {
                group: "Miembros".into(),
            },
            &ctx,
        )
        .expect("comando");
        assert_eq!(add.to_line(), "servergroupaddclient sgid=12 cldbid=5");

        let del = build_command(
            &ProbeAction::RemoveFromServerGroup { group: "12".into() },
            &ctx,
        )
        .expect("comando");
        assert_eq!(del.to_line(), "servergroupdelclient sgid=12 cldbid=5");

        let chgrp = build_command(
            &ProbeAction::SetChannelGroup {
                group: "Nuevo".into(),
                path: "Lobby".into(),
            },
            &ctx,
        )
        .expect("comando");
        assert_eq!(
            chgrp.to_line(),
            "setclientchannelgroup cgid=8 cid=9 cldbid=5"
        );
    }

    /// `clientaddperm`/`servergroupaddperm`: el nombre del permiso se
    /// NORMALIZA (U+0332, D6) ANTES de viajar y las flags van a 0 (F0: sin
    /// bit 0x8000 jamás).
    #[test]
    fn build_permisos_normalizan_el_nombre_y_usan_scratch() {
        let ctx = ctx_fase2();
        let client_perm = build_command(
            &ProbeAction::SetClientPermission {
                name: "i_client_talk\u{0332}_power".into(),
                value: 50,
            },
            &ctx,
        )
        .expect("comando");
        assert_eq!(
            client_perm.to_line(),
            "clientaddperm cldbid=5 permsid=i_client_talk_power permvalue=50 permnegated=0 \
             permskip=0"
        );

        let group_perm = build_command(
            &ProbeAction::SetGroupPermission {
                name: " b_channel_create_temporary ".into(),
                value: 1,
            },
            &ctx,
        )
        .expect("comando");
        assert_eq!(
            group_perm.to_line(),
            "servergroupaddperm sgid=384 permsid=b_channel_create_temporary permvalue=1 \
             permnegated=0 permskip=0"
        );
    }

    /// Sin target / sin scratch / grupo sin resolver → `Err` con motivo
    /// claro y SIN comando (`run_action` lo convierte en `Error{id: 0}` sin
    /// llamar a `exec`: por construcción no hay viaje al server).
    #[test]
    fn build_rangos_sin_target_o_scratch_o_grupo_fallan_sin_comando() {
        let vacio = ctx_of(&[], None, None, &[]);
        let err = build_command(
            &ProbeAction::AddToServerGroup {
                group: "Miembros".into(),
            },
            &vacio,
        )
        .expect_err("sin target");
        assert!(err.contains("case has no target"), "got: {err}");

        let err = build_command(
            &ProbeAction::SetGroupPermission {
                name: "x".into(),
                value: 1,
            },
            &vacio,
        )
        .expect_err("sin scratch");
        assert!(err.contains("case has no scratch_group"), "got: {err}");

        // Con target pero grupo desconocido (ni nombre ni id): el chequeo
        // del target pasa y el del grupo falla con su motivo propio.
        let sin_grupo = ctx_fase2();
        let err = build_command(
            &ProbeAction::RemoveFromServerGroup {
                group: "Fantasma".into(),
            },
            &sin_grupo,
        )
        .expect_err("grupo sin resolver");
        assert!(err.contains("unresolved group 'Fantasma'"), "got: {err}");

        // Target que nunca resolvió cldbid (0) → mensaje propio.
        let mut sin_cldbid = ctx_fase2();
        sin_cldbid.target_cldbid = Some(0);
        let err = build_command(
            &ProbeAction::SetClientPermission {
                name: "x".into(),
                value: 1,
            },
            &sin_cldbid,
        )
        .expect_err("target sin cldbid");
        assert!(err.contains("never resolved a cldbid"), "got: {err}");
    }

    /// Detalles `Allowed` EXACTOS de las cinco acciones (los ids que la IA
    /// necesita para leer la tabla).
    #[test]
    fn allowed_de_las_acciones_de_rangos_lleva_los_ids() {
        let ctx = ctx_fase2();
        let add = ProbeAction::AddToServerGroup {
            group: "Miembros".into(),
        };
        let del = ProbeAction::RemoveFromServerGroup { group: "12".into() };
        let chgrp = ProbeAction::SetChannelGroup {
            group: "Nuevo".into(),
            path: "Lobby".into(),
        };
        let client_perm = ProbeAction::SetClientPermission {
            name: "i_client_talk_power".into(),
            value: 50,
        };
        let group_perm = ProbeAction::SetGroupPermission {
            name: "b_channel_create_temporary".into(),
            value: 1,
        };
        assert_eq!(
            map_outcome(&add, Ok(vec![]), &ctx),
            ProbeOutcome::Allowed {
                detail: "added sgid=12 to cldbid=5".to_owned(),
            }
        );
        assert_eq!(
            map_outcome(&del, Ok(vec![]), &ctx),
            ProbeOutcome::Allowed {
                detail: "removed sgid=12 from cldbid=5".to_owned(),
            }
        );
        assert_eq!(
            map_outcome(&chgrp, Ok(vec![]), &ctx),
            ProbeOutcome::Allowed {
                detail: "set channel group cgid=8 cid=9 for cldbid=5".to_owned(),
            }
        );
        assert_eq!(
            map_outcome(&client_perm, Ok(vec![]), &ctx),
            ProbeOutcome::Allowed {
                detail: "set client perm 'i_client_talk_power'=50 on cldbid=5".to_owned(),
            }
        );
        assert_eq!(
            map_outcome(&group_perm, Ok(vec![]), &ctx),
            ProbeOutcome::Allowed {
                detail: "set group perm 'b_channel_create_temporary'=1 on sgid=384".to_owned(),
            }
        );
    }

    /// Veredictos del cable EN las acciones de rangos: 2568 resuelve el
    /// `failed_permid` (197 = i_permission_modify_power, techo global de
    /// escritura a GRUPOS — F0) y el 531 «already a member» sale tal cual
    /// como `Error` (es el experimento, no un fallo del arnés).
    #[test]
    fn denied_y_531_en_las_acciones_de_rangos() {
        let mut ctx = ctx_fase2();
        ctx.perm_names
            .insert(197, "i_permission_modify_power".to_owned());
        let outcome = map_outcome(
            &ProbeAction::SetGroupPermission {
                name: "b_channel_create_temporary".into(),
                value: 1,
            },
            Err(denied(Some(197))),
            &ctx,
        );
        assert_eq!(
            outcome,
            ProbeOutcome::Denied {
                perm: Some("i_permission_modify_power".to_owned()),
                id: 2568,
                msg: "insufficient client permissions".to_owned(),
            }
        );

        // 531 (F0: re-asignar un grupo ya asignado NO es idempotente).
        let outcome = map_outcome(
            &ProbeAction::AddToServerGroup {
                group: "Miembros".into(),
            },
            Err(ProbeError::Api(ApiError::Server(TsError::from_parts(
                531,
                "client is already a member of target group",
                None,
                None,
            )))),
            &ctx,
        );
        assert!(
            matches!(&outcome, ProbeOutcome::Error { id: 531, msg }
                if msg.contains("already a member")),
            "got: {outcome:?}"
        );
    }
}
