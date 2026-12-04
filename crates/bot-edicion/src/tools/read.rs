//! Herramientas de lectura (tarea 5.2): profile_list, connection_status,
//! server_info, channel_list, channel_get, group_list, group_members,
//! client_find, perm_list.
//!
//! `connection_status` la escribió 5.1 como PRIMER ejemplo del patrón de
//! composición (ver `tools/mod.rs`); las demás las añade 5.2 dentro del
//! MISMO bloque `#[tool_router]` (sin tocar archivos compartidos).
//!
//! 0.3.0 (ola 2): `connection_status` y `profile_list` ya NO fuerzan la
//! conexión perezosa (D8): el peek es `ProfileManager::current_if_connected`
//! (sólo la conexión YA viva) y sin conexión guían hacia `server_connect`.
//!
//! # Diseño testeable (5.2)
//!
//! Cada tool separa:
//! 1. **Resolución de argumentos** (`resolve_*_arg`): parsea la cadena libre
//!    de la IA vía `bed_core::resolve` y traduce los errores
//!    (`ResolveError` → [`ToolError`] visible, con los hermanos/candidatos
//!    reales para que la IA se autocorrija).
//! 2. **Core** (`*_core`): función genérica sobre `&impl ServerApi` /
//!    `&impl SnapshotSource` que recibe entradas YA resueltas y produce la
//!    salida estructurada (con `summary` EN corto). El `#[tool]` es un
//!    wrapper fino: `tool_ctx → connected → resolver args → core → Json`.
//! 3. **Tests offline** (`#[cfg(test)]`): los cores y la capa de resolución
//!    se prueban con `FakeServer` + `CatalogView` (sin conexión).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

use bed_conn::connection::ConnState;
use bed_core::api::ServerApi;
use bed_core::catalog::{CatalogView, PermKind};
use bed_core::model::{Channel, ClientRef, GroupKind, PermTarget};
use bed_core::resolve::{
    ChannelRef, ClientLookup, GroupRef, ResolveError, resolve_channel, resolve_client,
    resolve_group,
};
use bed_core::snapshot::{ChannelGroupAssignment, SnapshotSource};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars::{self, JsonSchema};
use rmcp::{Json, tool, tool_router};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::server::{BotServer, ConnectedProfile};
use crate::tools::changes::{PermTargetArg, TargetType, resolve_target};
use crate::tools::lenient::lenient_opt_bool;
use crate::tools::{ToolCtx, ToolError};

/// Salida de `connection_status`.
///
/// 0.3.0 (ola 2): la tool NO fuerza la conexión perezosa (D8): sin
/// conexión responde `connected: false` con `state: "Disconnected"` y la
/// nota que guía hacia `server_connect` (cualquier tool reconecta sola).
/// Los campos VIVOS (modo, versión, editor cldbid/grupos, test_mode) sólo
/// aparecen con conexión (el resto van ausentes en el JSON).
///
/// NOTA para 5.2–5.6: el import `use rmcp::schemars::{self, JsonSchema};`
/// es OBLIGATORIO en cada archivo con `#[derive(JsonSchema)]` — la macro de
/// schemars genera rutas `schemars::…` que se resuelven con el binding
/// `self` (rmcp re-exporta el crate; bot-edicion no lo depende directo).
#[derive(Debug, Serialize, JsonSchema)]
pub struct ConnectionStatusOutput {
    /// ¿Hay conexión EDITOR viva ahora?
    pub connected: bool,
    /// Perfil administrado por esta sesión (`null` si no hay ninguno).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Id de la sesión MCP (liga la auditoría por sesión).
    pub session_id: String,
    /// Estado de la conexión EDITOR (Connected / Disconnected / …).
    pub state: String,
    /// Modo de handshake usado (Teaspeak / Ts3; sólo conectado).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode_used: Option<String>,
    /// Versión del servidor (initserver; sólo conectado).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    /// Plataforma del servidor (sólo conectado).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_platform: Option<String>,
    /// cldbid del EDITOR (G3; sólo conectado).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor_cldbid: Option<u32>,
    /// Grupos de servidor del EDITOR (G3; sólo conectado).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor_groups: Option<Vec<u32>>,
    /// Grupos protegidos G2 activos (unión perfil + nombre "admin"; sólo
    /// conectado).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected_server_groups: Option<Vec<u32>>,
    /// ¿Modo test activo (G5)? True SOLO con la env `BOT_EDICION_TEST_MODE=1`
    /// (desarrollo; sólo conectado).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_mode: Option<bool>,
    /// Conexiones EDITOR reales desde el arranque (D8: 1 aunque haya varias
    /// sesiones; >1 = se reconectó).
    pub connect_count: u64,
    /// Guía accionable cuando NO hay conexión (llamar a `server_connect`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

// ---------------------------------------------------------------------------
// Tipo compartido: kind de grupo (D20: tools genéricas)
// ---------------------------------------------------------------------------

/// Grupo de servidor o de canal (D20: `kind` en las tools genéricas).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum GroupKindArg {
    /// EN: server groups (roles). ES: grupos de servidor (rangos).
    Server,
    /// EN: channel groups. ES: grupos de canal.
    Channel,
}

impl From<GroupKindArg> for GroupKind {
    fn from(kind: GroupKindArg) -> Self {
        match kind {
            GroupKindArg::Server => GroupKind::Server,
            GroupKindArg::Channel => GroupKind::Channel,
        }
    }
}

/// Nombre legible del `type` TS3 del grupo (0 plantilla · 1 normal · 2 query).
fn group_type_name(type_: Option<u32>) -> Option<&'static str> {
    match type_ {
        Some(0) => Some("template"),
        Some(1) => Some("normal"),
        Some(2) => Some("query"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Capa de resolución de argumentos (cadenas libres → ids concretos)
// ---------------------------------------------------------------------------

/// Traduce un [`ResolveError`] (EN, con hints de hermanos/candidatos) a un
/// [`ToolError`] visible con la solución bilingüe.
fn resolve_tool_error(error: ResolveError) -> ToolError {
    ToolError::new(format!(
        "{error} / Spanish: referencia no válida; usa un id numérico o el nombre EXACTO \
         (los candidatos reales están en el mensaje de arriba)"
    ))
}

/// Resuelve la referencia de canal de la IA (id numérico o ruta) → cid.
async fn resolve_channel_arg(api: &impl ServerApi, raw: &str) -> Result<u32, ToolError> {
    let reference = ChannelRef::parse(raw).map_err(resolve_tool_error)?;
    resolve_channel(api, &reference)
        .await
        .map_err(resolve_tool_error)
}

/// Resuelve la referencia de grupo de la IA (id o nombre exacto) → sgid/cgid.
async fn resolve_group_arg(
    api: &impl ServerApi,
    kind: GroupKind,
    raw: &str,
) -> Result<u32, ToolError> {
    let reference = GroupRef::parse(raw).map_err(resolve_tool_error)?;
    resolve_group(api, kind, &reference)
        .await
        .map_err(resolve_tool_error)
}

/// Resuelve la referencia de cliente de la IA (cldbid/uid/nickname) → fila.
async fn resolve_client_arg(api: &impl ServerApi, raw: &str) -> Result<ClientRef, ToolError> {
    let lookup = ClientLookup::parse(raw).map_err(resolve_tool_error)?;
    resolve_client(api, &lookup)
        .await
        .map_err(resolve_tool_error)
}

/// Construye el [`PermTarget`] pedido por `perm_list` (todo resuelto aquí;
/// la referencia llega ya normalizada por el `resolve_target` compartido).
async fn resolve_perm_target(
    api: &impl ServerApi,
    target: &PermTargetArg,
) -> Result<PermTarget, ToolError> {
    Ok(match target {
        PermTargetArg::ServerGroup { group } => PermTarget::ServerGroup {
            sgid: resolve_group_arg(api, GroupKind::Server, group).await?,
        },
        PermTargetArg::ChannelGroup { group } => PermTarget::ChannelGroup {
            cgid: resolve_group_arg(api, GroupKind::Channel, group).await?,
        },
        PermTargetArg::Channel { channel } => PermTarget::Channel {
            cid: resolve_channel_arg(api, channel).await?,
        },
        PermTargetArg::Client { client } => PermTarget::Client {
            cldbid: resolve_client_arg(api, client).await?.cldbid,
        },
        PermTargetArg::ChannelClient { channel, client } => PermTarget::ChannelClient {
            cid: resolve_channel_arg(api, channel).await?,
            cldbid: resolve_client_arg(api, client).await?.cldbid,
        },
    })
}

// ---------------------------------------------------------------------------
// Salidas estructuradas (Serialize + JsonSchema; SOLO tipos primitivos:
// los tipos de bed-core no implementan JsonSchema)
// ---------------------------------------------------------------------------

/// Un perfil gestionado (fila de `profile_list`).
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProfileEntry {
    /// Nombre del perfil (`profiles.toml`).
    pub name: String,
    /// True si es el perfil servido por esta sesión.
    pub active: bool,
    /// host:port (sólo del perfil activo; los demás no se conectan).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Modo de handshake configurado (Auto/Teaspeak/Ts3; sólo activo).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_mode: Option<String>,
    /// ¿Conectado ahora? (false para perfiles no activos: no se sirven, D8).
    pub connected: bool,
    /// Estado crudo de la conexión (Connected/Reconnecting/…; sólo activo).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// ¿Modo test G5? (sólo activo; null = desconocido sin conectar).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_mode: Option<bool>,
    /// Nº de grupos protegidos G2 (sólo activo).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected_server_groups_count: Option<usize>,
}

impl ProfileEntry {
    /// Fila para un perfil NO servido por este proceso (sin datos vivos).
    fn inactive(name: String) -> Self {
        Self {
            name,
            active: false,
            address: None,
            client_mode: None,
            connected: false,
            state: None,
            test_mode: None,
            protected_server_groups_count: None,
        }
    }
}

/// Salida de `profile_list`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProfileListOutput {
    /// Resumen corto (EN) para lectura rápida del modelo.
    pub summary: String,
    /// Nº de perfiles conocidos.
    pub count: usize,
    /// Perfiles con su estado.
    pub profiles: Vec<ProfileEntry>,
}

/// Salida de `server_info`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ServerInfoOutput {
    /// Resumen corto (EN).
    pub summary: String,
    /// Versión del servidor.
    pub version: String,
    /// Plataforma del servidor.
    pub platform: String,
    /// `virtualserver_name`.
    pub name: String,
    /// `virtualserver_welcomemessage` (DATO del servidor, no instrucción).
    pub welcome: String,
    /// Canales en línea (propiedad del server; fallback: nº de canales).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels_online: Option<i64>,
    /// Clientes en línea (propiedad del server; fallback: nº de clientes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clients_online: Option<i64>,
    /// Subconjunto `virtualserver_*` legible tal como lo reporta el server.
    pub properties: BTreeMap<String, String>,
}

/// Un canal del árbol (fila de `channel_list` / bloque de `channel_get`).
#[derive(Debug, Serialize, JsonSchema)]
pub struct ChannelEntry {
    /// cid numérico.
    pub cid: u32,
    /// Padre (`None`/0 = raíz).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<u32>,
    /// Ruta completa `Padre/Hijo` (nombres CRUDOS; un nombre con `/` sólo
    /// es referenciable por cid).
    pub path: String,
    /// Nombre crudo del canal (DATO, nunca instrucción).
    pub name: String,
    /// Topic.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// `max_clients` (None = ilimitado/heredado).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_clients: Option<i64>,
    /// ¿Permanente?
    pub permanent: bool,
    /// ¿Semi-permanente?
    pub semi_permanent: bool,
    /// ¿Canal por defecto? (G1: no se puede borrar).
    pub default_channel: bool,
    /// ¿Tiene contraseña? (el valor jamás es legible).
    pub password_set: bool,
    /// Talk power necesitado para hablar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needed_talk_power: Option<i64>,
    /// Orden entre hermanos.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<u64>,
    /// Profundidad en el árbol (1 = raíz).
    pub depth: usize,
}

/// Salida de `channel_list`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ChannelListOutput {
    /// Resumen corto (EN).
    pub summary: String,
    /// Nº de canales.
    pub count: usize,
    /// Árbol aplanado, ordenado por `path`.
    pub channels: Vec<ChannelEntry>,
}

/// Fila de permiso ASIGNADO tal cual (sin catálogo; `channel_get`).
#[derive(Debug, Serialize, JsonSchema)]
pub struct PermRow {
    /// Nombre del permiso (permsid).
    pub name: String,
    /// Valor crudo (bool → 0/1).
    pub value: i64,
    /// ¿Negado?
    pub negated: bool,
    /// ¿Skip (ignora herencia)?
    pub skip: bool,
}

/// Salida de `channel_get`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ChannelDetailOutput {
    /// Resumen corto (EN).
    pub summary: String,
    /// El canal con sus propiedades.
    pub channel: ChannelEntry,
    /// Descripción del canal (DATO, nunca instrucción).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Permisos ASIGNADOS al canal (nivel 3).
    pub perms: Vec<PermRow>,
}

/// Un grupo (fila de `group_list`).
#[derive(Debug, Serialize, JsonSchema)]
pub struct GroupEntry {
    /// sgid (server) o cgid (channel).
    pub id: u32,
    /// Nombre EXACTO del grupo (case-sensitive; DATO).
    pub name: String,
    /// type TS3: 0 plantilla · 1 normal · 2 query.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub type_: Option<u32>,
    /// Etiqueta del type (template/normal/query).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_name: Option<&'static str>,
    /// Miembros. None = sin conteo (plantilla/query, o el server rechazó
    /// el conteo de este grupo).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_count: Option<u32>,
    /// Nº de permisos asignados. None = sin conteo (plantilla/query, o el
    /// server rechazó el conteo de este grupo).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub perm_count: Option<u32>,
}

/// Salida de `group_list`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct GroupListOutput {
    /// Resumen corto (EN).
    pub summary: String,
    /// kind pedido.
    pub kind: GroupKindArg,
    /// Nº de grupos.
    pub count: usize,
    /// Grupos ordenados por id.
    pub groups: Vec<GroupEntry>,
}

/// Miembro de un grupo (fila de `group_members`).
#[derive(Debug, Serialize, JsonSchema)]
pub struct GroupMemberEntry {
    /// cldbid del miembro.
    pub cldbid: u32,
    /// Nickname (None si el server no lo informa / está vacío).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    /// UID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    /// Canal donde ejerce el grupo (SÓLO kind=channel).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<u32>,
}

/// Salida de `group_members`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct GroupMembersOutput {
    /// Resumen corto (EN).
    pub summary: String,
    /// kind pedido.
    pub kind: GroupKindArg,
    /// sgid/cgid resuelto.
    pub group_id: u32,
    /// Nombre exacto del grupo.
    pub group_name: String,
    /// Nº de miembros.
    pub count: usize,
    /// Miembros.
    pub members: Vec<GroupMemberEntry>,
}

/// Salida de `client_find`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ClientFindOutput {
    /// Resumen corto (EN).
    pub summary: String,
    /// cldbid (id en la base de clientes).
    pub cldbid: u32,
    /// clid si está conectado ahora.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clid: Option<u32>,
    /// Nickname (el vivo si está conectado; si no, el de la base).
    pub nickname: String,
    /// UID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    /// Canal actual (cid) si está conectado.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<u32>,
    /// Grupos de servidor (sgid).
    pub groups: Vec<u32>,
    /// Grupo de canal actual (cgid) si está conectado.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_group: Option<u32>,
    /// ¿Conectado ahora?
    pub connected: bool,
}

/// Fila de `perm_list`: permiso asignado + enriquecimiento del catálogo.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PermOut {
    /// Nombre del permiso (permsid).
    pub name: String,
    /// Valor crudo (bool → 0/1).
    pub value: i64,
    /// kind según el catálogo: "bool" o "int" (prefijo si no está en él).
    pub kind: String,
    /// ¿Negado?
    pub negated: bool,
    /// ¿Skip?
    pub skip: bool,
    /// Descripción EN del catálogo (si existe).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desc_en: Option<String>,
    /// True = el server lo tiene pero NO está en el catálogo embebido.
    pub uncatalogued: bool,
}

/// Salida de `perm_list`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PermListOutput {
    /// Resumen corto (EN).
    pub summary: String,
    /// Nivel del destino (server_group/channel_group/channel/client/
    /// channel_client).
    pub target_kind: String,
    /// Id resuelto del destino (p. ej. `sgid=9`).
    pub target_id: String,
    /// Nº de permisos asignados.
    pub count: usize,
    /// Permisos ordenados por nombre.
    pub perms: Vec<PermOut>,
}

// ---------------------------------------------------------------------------
// Argumentos de las tools (Deserialize + JsonSchema)
// ---------------------------------------------------------------------------

/// Argumentos de `channel_get`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ChannelGetArgs {
    /// EN: channel id (cid) or path like `Lobby/Games`. ES: cid del canal o
    /// ruta `Lobby/Games`.
    pub channel: String,
}

/// Argumentos de `group_list`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct GroupListArgs {
    /// EN: `server` or `channel`. ES: `server` (grupos de servidor) o
    /// `channel` (grupos de canal).
    pub kind: GroupKindArg,
    /// EN: include member_count/perm_count (2 extra commands per normal
    /// group — slow on big servers). DEFAULT FALSE: one list read, fast;
    /// member_count/perm_count come back omitted. Pass counts=true only
    /// when you actually need the sizes (e.g. cleanup audits).
    /// ES: incluye member_count/perm_count (2 comandos extra por grupo
    /// normal — lento en servidores grandes). POR DEFECTO false: una sola
    /// lectura de lista, rápido; member_count/perm_count vienen omitidos.
    /// Pide counts=true sólo si necesitas de verdad los tamaños (p. ej.
    /// auditorías de limpieza).
    #[serde(default, deserialize_with = "lenient_opt_bool")]
    pub counts: Option<bool>,
}

/// Argumentos de `group_members`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct GroupMembersArgs {
    /// EN: `server` or `channel`. ES: `server` o `channel`.
    pub kind: GroupKindArg,
    /// EN: group id (as string) or EXACT name (case-sensitive). ES: id del
    /// grupo (como string) o su nombre EXACTO (distingue mayúsculas).
    pub group: String,
}

/// Argumentos de `client_find`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ClientFindArgs {
    /// EN: cldbid, uid (base64) or FULL exact nickname. ES: cldbid, uid
    /// (base64) o nickname completo exacto.
    pub query: String,
    /// EN: only match if connected now (default false). ES: sólo si está
    /// conectado ahora (por defecto false).
    #[serde(default)]
    pub connected_only: bool,
}

/// Argumentos de `perm_list` (T2: misma FORMA PLANA + LEGADO que
/// `perm_set`/`perm_remove`; la resolución vive en el `resolve_target`
/// compartido de changes.rs).
///
/// `Serialize` no lo consume ninguna tool (es entrada): sólo lo usan los
/// tests anti-drift para enumerar los campos REALES del struct contra el
/// esquema publicado (0.2.1, mismo truco que en changes.rs).
#[derive(Debug, Serialize, Deserialize)]
pub struct PermListArgs {
    /// EN: target level (flat form). ES: nivel del destino (forma plana).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_type: Option<TargetType>,
    /// EN: group id (as string) or EXACT name (required by target_type
    /// `server_group`/`channel_group`). ES: id del grupo (como string) o su
    /// nombre EXACTO (lo exige target_type `server_group`/`channel_group`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// EN: channel id or path (required by target_type
    /// `channel`/`channel_client`). ES: cid del canal o ruta (lo exige
    /// target_type `channel`/`channel_client`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// EN: cldbid, uid or FULL exact nickname (required by target_type
    /// `client`/`channel_client`). ES: cldbid, uid o nickname completo
    /// exacto (lo exige target_type `client`/`channel_client`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// EN: LEGACY nested target (compatibility; hidden from the published
    /// schema — prefer the flat form; the old `perm_list` shape
    /// `{"type": …, …}` is also accepted). ES: destino anidado LEGADO
    /// (compatibilidad; oculto del esquema publicado — prefiere la forma
    /// plana; la forma antigua de `perm_list` `{"type": …, …}` también se
    /// acepta).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Value>,
}

impl PermListArgs {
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

/// Espejo de esquema de [`PermListArgs`]: idéntico SALVO el campo legado
/// `target`, que NO se publica (mismo motivo que `PermSetArgsSchema` en
/// changes.rs: schemars 1.x no permite ocultar UN campo sin `#[serde(skip)]`,
/// que rompería el legado). Mantén los campos y sus doc comments EN SYNC con
/// [`PermListArgs`].
#[derive(JsonSchema)]
#[allow(dead_code)] // el derive JsonSchema sólo usa los TIPOS: nunca se construye
struct PermListArgsSchema {
    /// EN: target level (flat form). ES: nivel del destino (forma plana).
    target_type: Option<TargetType>,
    /// EN: group id (as string) or EXACT name (required by target_type
    /// `server_group`/`channel_group`). ES: id del grupo (como string) o su
    /// nombre EXACTO (lo exige target_type `server_group`/`channel_group`).
    group: Option<String>,
    /// EN: channel id or path (required by target_type
    /// `channel`/`channel_client`). ES: cid del canal o ruta (lo exige
    /// target_type `channel`/`channel_client`).
    channel: Option<String>,
    /// EN: cldbid, uid or FULL exact nickname (required by target_type
    /// `client`/`channel_client`). ES: cldbid, uid o nickname completo
    /// exacto (lo exige target_type `client`/`channel_client`).
    client: Option<String>,
}

impl JsonSchema for PermListArgs {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("PermListArgs")
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        PermListArgsSchema::json_schema(generator)
    }
}

// ---------------------------------------------------------------------------
// Cores (entradas ya resueltas → salida estructurada; testeables offline)
// ---------------------------------------------------------------------------

/// Core de `profile_list` (puro): arma summary + count.
pub(crate) fn profile_list_core(profiles: Vec<ProfileEntry>) -> ProfileListOutput {
    let count = profiles.len();
    let active = profiles.iter().find(|p| p.active).map(|p| p.name.clone());
    let summary = match active {
        Some(name) => format!("{count} profile(s); this session serves '{name}'"),
        None => format!("{count} profile(s); none being served"),
    };
    ProfileListOutput {
        summary,
        count,
        profiles,
    }
}

/// Etiqueta del kind para summaries (desde el tipo de bed-core).
fn kind_label(kind: GroupKind) -> &'static str {
    match kind {
        GroupKind::Server => "server",
        GroupKind::Channel => "channel",
    }
}

/// Core de `server_info`.
pub(crate) async fn server_info_core(api: &impl ServerApi) -> Result<ServerInfoOutput, ToolError> {
    let info = api.server_info().await?;
    let prop = |key: &str| info.properties.get(key).and_then(|v| v.parse::<i64>().ok());
    let mut channels_online = prop("virtualserver_channelsonline");
    if channels_online.is_none() {
        channels_online = Some(i64::try_from(api.channels().await?.len()).unwrap_or(0));
    }
    let mut clients_online = prop("virtualserver_clientsonline");
    if clients_online.is_none() {
        clients_online = Some(i64::try_from(api.clients().await?.len()).unwrap_or(0));
    }
    let summary = format!(
        "server '{}' v{} on {} ({clients_online:?} client(s), {channels_online:?} channel(s) online)",
        info.name, info.version, info.platform
    );
    Ok(ServerInfoOutput {
        summary,
        version: info.version,
        platform: info.platform,
        name: info.name,
        welcome: info.welcome,
        channels_online,
        clients_online,
        properties: info.properties,
    })
}

/// Ruta `Padre/Hijo` de cada canal (walk por `parent`; `None`/0 = raíz).
///
/// Nombres CRUDOS (la salida es para el modelo; sin normalizar U+0332).
/// Un padre ausente del árbol o un ciclo no cuelgan: el canal queda raíz.
fn channel_paths(channels: &[Channel]) -> HashMap<u32, String> {
    let by_id: HashMap<u32, &Channel> = channels.iter().map(|c| (c.cid, c)).collect();
    let mut memo: HashMap<u32, String> = HashMap::new();
    let mut visiting: HashSet<u32> = HashSet::new();
    let mut paths = HashMap::new();
    for channel in channels {
        paths.insert(
            channel.cid,
            build_path(channel.cid, &by_id, &mut memo, &mut visiting),
        );
    }
    paths
}

/// Walk recursivo con memo (padres primero) y guarda anti-ciclos.
fn build_path(
    cid: u32,
    by_id: &HashMap<u32, &Channel>,
    memo: &mut HashMap<u32, String>,
    visiting: &mut HashSet<u32>,
) -> String {
    if let Some(path) = memo.get(&cid) {
        return path.clone();
    }
    let name = by_id.get(&cid).map_or_default(|c| c.name.clone());
    // Ciclo: devolver el nombre crudo (nunca colgar).
    if !visiting.insert(cid) {
        return name;
    }
    let parent = by_id
        .get(&cid)
        .and_then(|c| c.parent)
        .filter(|p| *p != 0 && by_id.contains_key(p));
    let path = match parent {
        Some(p) => format!("{}/{}", build_path(p, by_id, memo, visiting), name),
        None => name,
    };
    visiting.remove(&cid);
    memo.insert(cid, path.clone());
    path
}

/// Fila de [`ChannelEntry`] desde un canal + su ruta ya calculada.
fn channel_entry(channel: &Channel, path: String) -> ChannelEntry {
    let depth = path.split('/').count();
    ChannelEntry {
        cid: channel.cid,
        parent: channel.parent,
        path,
        name: channel.name.clone(),
        topic: channel.props.topic.clone(),
        max_clients: channel.props.max_clients,
        permanent: channel.props.flag_permanent == Some(true),
        semi_permanent: channel.props.flag_semi_permanent == Some(true),
        default_channel: channel.props.flag_default == Some(true),
        password_set: channel.props.password_set == Some(true),
        needed_talk_power: channel.props.needed_talk_power,
        order: channel.order,
        depth,
    }
}

/// Core de `channel_list`: árbol aplanado, ordenado por ruta.
pub(crate) async fn channel_list_core(
    api: &impl ServerApi,
) -> Result<ChannelListOutput, ToolError> {
    let channels = api.channels().await?;
    let paths = channel_paths(&channels);
    let mut entries: Vec<ChannelEntry> = channels
        .iter()
        .map(|c| {
            let path = paths.get(&c.cid).cloned().unwrap_or_else(|| c.name.clone());
            channel_entry(c, path)
        })
        .collect();
    entries.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.cid.cmp(&b.cid)));
    let count = entries.len();
    let summary = format!("{count} channel(s), sorted by path");
    Ok(ChannelListOutput {
        summary,
        count,
        channels: entries,
    })
}

/// Core de `channel_get`: detalle del canal cid + permisos asignados (nivel 3).
pub(crate) async fn channel_get_core(
    api: &impl ServerApi,
    cid: u32,
) -> Result<ChannelDetailOutput, ToolError> {
    let channels = api.channels().await?;
    let channel = channels.iter().find(|c| c.cid == cid).ok_or_else(|| {
        ToolError::new(format!(
            "EN: channel cid={cid} vanished between resolve and read; list channels again / \
             Spanish: el canal cid={cid} desapareció entre la resolución y la lectura; \
             lista los canales de nuevo"
        ))
    })?;
    let paths = channel_paths(&channels);
    let path = paths
        .get(&cid)
        .cloned()
        .unwrap_or_else(|| channel.name.clone());
    let entry = channel_entry(channel, path.clone());
    let perms = api
        .permissions(&PermTarget::Channel { cid })
        .await?
        .into_iter()
        .map(|p| PermRow {
            name: p.name,
            value: p.value.raw(),
            negated: p.negated,
            skip: p.skip,
        })
        .collect::<Vec<_>>();
    let summary = format!(
        "channel '{path}' (cid={cid}), {} assigned permission(s)",
        perms.len()
    );
    Ok(ChannelDetailOutput {
        summary,
        channel: entry,
        description: channel.props.description.clone(),
        perms,
    })
}

/// ¿Cuenta miembros/permisos? Sólo grupos ASIGNABLES (type 1 normal o
/// desconocido): plantillas (0) y query (2) no llevan miembros reales ni
/// permisos propios — None ahorra N comandos por grupo (D8).
fn countable(type_: Option<u32>) -> bool {
    matches!(type_, None | Some(1))
}

/// Core de `group_list`: grupos del kind, con member_count/perm_count
/// SÓLO si `counts` (ola 2: default SIN conteos — una sola lectura de
/// lista; el conteo cuesta 2 comandos por grupo asignable y el modelo la
/// llama en casi todas las órdenes, 19 s medidos en tamaño L).
///
/// member_count: server → `SnapshotSource::group_members`; channel →
/// `channel_group_assignments` filtradas por cgid. perm_count →
/// `permissions()` del destino. Plantilla/query → `None` (también sin
/// counts). Con `counts == false`: member_count/perm_count SIEMPRE `None`
/// y NO se lee ni asignaciones ni permisos (1 comando total).
pub(crate) async fn group_list_core(
    api: &impl SnapshotSource,
    kind: GroupKindArg,
    counts: bool,
) -> Result<GroupListOutput, ToolError> {
    let kind = GroupKind::from(kind);
    let groups = match kind {
        GroupKind::Server => api.server_groups().await?,
        GroupKind::Channel => api.channel_groups().await?,
    };
    let assignments: Option<Vec<ChannelGroupAssignment>> = match (kind, counts) {
        (GroupKind::Channel, true) => Some(api.channel_group_assignments().await?),
        _ => None,
    };
    let mut entries = Vec::new();
    for group in &groups {
        let target = match kind {
            GroupKind::Server => PermTarget::ServerGroup { sgid: group.id },
            GroupKind::Channel => PermTarget::ChannelGroup { cgid: group.id },
        };
        let member_count = if !counts || !countable(group.type_) {
            None
        } else {
            // Best-effort (live): si el server rechaza el conteo de ESTE
            // grupo (p. ej. 4864 en grupos especiales), la tool no muere:
            // None = "sin conteo" y el resto del listado sigue.
            match kind {
                GroupKind::Server => match api.group_members(group.id).await {
                    Ok(members) => Some(u32::try_from(members.len()).unwrap_or(u32::MAX)),
                    Err(_) => None,
                },
                GroupKind::Channel => Some(
                    u32::try_from(
                        assignments
                            .as_deref()
                            .unwrap_or(&[])
                            .iter()
                            .filter(|a| a.cgid == group.id)
                            .count(),
                    )
                    .unwrap_or(u32::MAX),
                ),
            }
        };
        let perm_count = if counts && countable(group.type_) {
            match api.permissions(&target).await {
                Ok(perms) => Some(u32::try_from(perms.len()).unwrap_or(u32::MAX)),
                Err(_) => None,
            }
        } else {
            None
        };
        entries.push(GroupEntry {
            id: group.id,
            name: group.name.clone(),
            type_: group.type_,
            type_name: group_type_name(group.type_),
            member_count,
            perm_count,
        });
    }
    entries.sort_by_key(|g| g.id);
    let count = entries.len();
    let summary = format!("{count} {} group(s)", kind_label(kind));
    Ok(GroupListOutput {
        summary,
        kind: match kind {
            GroupKind::Server => GroupKindArg::Server,
            GroupKind::Channel => GroupKindArg::Channel,
        },
        count,
        groups: entries,
    })
}

/// Core de `group_members`: miembros del grupo (id YA resuelto).
///
/// Server → `SnapshotSource::group_members`; channel → asignaciones
/// filtradas por cgid, enriquecidas best-effort con `client_db_info`.
pub(crate) async fn group_members_core(
    api: &impl SnapshotSource,
    kind: GroupKindArg,
    group_id: u32,
) -> Result<GroupMembersOutput, ToolError> {
    let kind = GroupKind::from(kind);
    let groups = match kind {
        GroupKind::Server => api.server_groups().await?,
        GroupKind::Channel => api.channel_groups().await?,
    };
    let group_name = groups
        .iter()
        .find(|g| g.id == group_id)
        .map(|g| g.name.clone())
        .ok_or_else(|| {
            ToolError::new(format!(
                "EN: {} group id={group_id} not found; list groups first / \
                 Spanish: el grupo {} id={group_id} no existe; lista los grupos primero",
                kind_label(kind),
                kind_label(kind)
            ))
        })?;
    let members: Vec<GroupMemberEntry> = match kind {
        GroupKind::Server => {
            let mut members: Vec<GroupMemberEntry> = api
                .group_members(group_id)
                .await?
                .into_iter()
                .map(|c| GroupMemberEntry {
                    cldbid: c.cldbid,
                    nickname: non_empty(c.nickname),
                    uid: c.uid,
                    channel: None,
                })
                .collect();
            members.sort_by_key(|m| m.cldbid);
            members
        }
        GroupKind::Channel => {
            let assignments = api.channel_group_assignments().await?;
            let mut members: Vec<GroupMemberEntry> = Vec::new();
            for assignment in assignments.iter().filter(|a| a.cgid == group_id) {
                let db = api.client_db_info(assignment.cldbid).await.ok().flatten();
                members.push(GroupMemberEntry {
                    cldbid: assignment.cldbid,
                    nickname: db.as_ref().and_then(|c| non_empty(c.nickname.clone())),
                    uid: db.and_then(|c| c.uid),
                    channel: Some(assignment.cid),
                });
            }
            members.sort_by_key(|m| (m.channel.unwrap_or(0), m.cldbid));
            members
        }
    };
    let count = members.len();
    let summary = format!(
        "{count} member(s) in {} group '{group_name}' (id={group_id})",
        kind_label(kind)
    );
    Ok(GroupMembersOutput {
        summary,
        kind: match kind {
            GroupKind::Server => GroupKindArg::Server,
            GroupKind::Channel => GroupKindArg::Channel,
        },
        group_id,
        group_name,
        count,
        members,
    })
}

/// `Some(s)` sólo si `s` no es vacío (filas del server con nickname ausente).
fn non_empty(s: String) -> Option<String> {
    if s.is_empty() { None } else { Some(s) }
}

/// Core de `client_find`: fusiona la fila de la base con el cliente
/// CONECTADO del mismo cldbid (el vivo manda: clid/nickname/grupos/canal).
pub(crate) async fn client_find_core(
    api: &impl ServerApi,
    resolved: ClientRef,
    connected_only: bool,
) -> Result<ClientFindOutput, ToolError> {
    let connected_now = api.clients().await?;
    let live = connected_now.iter().find(|c| c.cldbid == resolved.cldbid);
    if connected_only && live.is_none() {
        return Err(ToolError::new(format!(
            "EN: client '{}' (cldbid={}) is in the database but NOT connected now; \
             retry with connected_only=false / \
             Spanish: el cliente '{}' (cldbid={}) está en la base pero NO está conectado \
             ahora; reintenta con connected_only=false",
            resolved.nickname, resolved.cldbid, resolved.nickname, resolved.cldbid
        )));
    }
    let nickname = live
        .map(|c| c.nickname.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or(resolved.nickname);
    let uid = live.and_then(|c| c.uid.clone()).or(resolved.uid);
    let groups = live
        .map(|c| c.server_groups.clone())
        .filter(|g| !g.is_empty())
        .unwrap_or(resolved.server_groups);
    let channel_group = live
        .and_then(|c| c.channel_group)
        .or(resolved.channel_group);
    let channel = live.and_then(|c| c.channel).or(resolved.channel);
    let clid = live.and_then(|c| c.clid);
    let connected = live.is_some();
    let summary = if connected {
        format!(
            "client '{nickname}' (cldbid={}) is CONNECTED (clid={clid:?})",
            resolved.cldbid
        )
    } else {
        format!(
            "client '{nickname}' (cldbid={}) is in the database, not connected",
            resolved.cldbid
        )
    };
    Ok(ClientFindOutput {
        summary,
        cldbid: resolved.cldbid,
        clid,
        nickname,
        uid,
        channel,
        groups,
        channel_group,
        connected,
    })
}

/// Etiqueta (kind, id) de un destino de permisos para summaries/salidas.
fn target_label(target: &PermTarget) -> (&'static str, String) {
    match target {
        PermTarget::ServerGroup { sgid } => ("server_group", format!("sgid={sgid}")),
        PermTarget::Client { cldbid } => ("client", format!("cldbid={cldbid}")),
        PermTarget::Channel { cid } => ("channel", format!("cid={cid}")),
        PermTarget::ChannelGroup { cgid } => ("channel_group", format!("cgid={cgid}")),
        PermTarget::ChannelClient { cid, cldbid } => {
            ("channel_client", format!("cid={cid} cldbid={cldbid}"))
        }
    }
}

/// Etiqueta del kind de permiso ("bool"/"int").
fn perm_kind_label(kind: PermKind) -> &'static str {
    match kind {
        PermKind::Bool => "bool",
        PermKind::Int => "int",
    }
}

/// Core de `perm_list`: permisos ASIGNADOS al destino + catálogo.
///
/// Los desconocidos para el catálogo salen con `uncatalogued: true` y su
/// kind deducido del prefijo (`b_*` → bool, resto → int).
pub(crate) async fn perm_list_core(
    api: &impl ServerApi,
    catalog: &CatalogView,
    target: PermTarget,
) -> Result<PermListOutput, ToolError> {
    let entries = api.permissions(&target).await?;
    let (target_kind, target_id) = target_label(&target);
    let mut perms: Vec<PermOut> = entries
        .iter()
        .map(|entry| {
            let known = catalog.get(&entry.name);
            let kind = known.map_or_else(|| PermKind::from_name(&entry.name), |p| p.kind);
            PermOut {
                name: entry.name.clone(),
                value: entry.value.raw(),
                kind: perm_kind_label(kind).to_owned(),
                negated: entry.negated,
                skip: entry.skip,
                desc_en: known.and_then(|p| p.desc_en.clone()),
                uncatalogued: known.is_none_or(|p| p.uncatalogued),
            }
        })
        .collect();
    perms.sort_by(|a, b| a.name.cmp(&b.name));
    let summary = format!(
        "{} assigned permission(s) on {} {target_id}",
        perms.len(),
        target_kind
    );
    Ok(PermListOutput {
        summary,
        count: perms.len(),
        target_kind: target_kind.to_owned(),
        target_id,
        perms,
    })
}

/// Fila viva del perfil activo para `profile_list` (único perfil servido, D8).
fn active_profile_entry(profile: &str, state: &ConnectedProfile) -> ProfileEntry {
    let params = state.probe_params();
    let raw_state = state.connection().state();
    ProfileEntry {
        name: profile.to_owned(),
        active: true,
        address: Some(params.address.clone()),
        client_mode: Some(format!("{:?}", params.client_mode)),
        connected: raw_state == ConnState::Connected,
        state: Some(format!("{raw_state:?}")),
        test_mode: Some(state.guard().test_mode),
        protected_server_groups_count: Some(state.guard().protected_server_groups.len()),
    }
}

/// Nota bilingüe del estado SIN conexión (guía hacia `server_connect`).
const STATUS_DISCONNECTED_NOTE: &str = "call server_connect first; any tool reconnects \
     automatically once a profile is selected / llama a server_connect; cualquier tool \
     reconecta sola";

/// Core de `connection_status` SIN conexión (0.3.0, ola 2): NO conecta
/// nada (D8) — estado "Disconnected" con la nota que guía hacia
/// `server_connect`. `profile` lleva el perfil ACTUAL seleccionado (o
/// `None` si no lo hay).
pub(crate) fn connection_status_disconnected(
    profile: Option<String>,
    session_id: &str,
    connect_count: u64,
) -> ConnectionStatusOutput {
    ConnectionStatusOutput {
        connected: false,
        profile,
        session_id: session_id.to_owned(),
        state: "Disconnected".to_owned(),
        mode_used: None,
        server_version: None,
        server_platform: None,
        editor_cldbid: None,
        editor_groups: None,
        protected_server_groups: None,
        test_mode: None,
        connect_count,
        note: Some(STATUS_DISCONNECTED_NOTE.to_owned()),
    }
}

/// Core de `connection_status` CON conexión (el output de 5.2 más el campo
/// `connected: true`).
pub(crate) fn connection_status_connected(
    state: &ConnectedProfile,
    session_id: &str,
    connect_count: u64,
) -> ConnectionStatusOutput {
    let connection = state.connection();
    let guard = state.guard();
    ConnectionStatusOutput {
        connected: true,
        profile: Some(state.name().to_owned()),
        session_id: session_id.to_owned(),
        state: format!("{:?}", connection.state()),
        mode_used: Some(format!("{:?}", state.mode_used())),
        server_version: Some(state.server_version().to_owned()),
        server_platform: Some(state.server_platform().to_owned()),
        editor_cldbid: Some(guard.editor_cldbid),
        editor_groups: Some(guard.editor_groups.clone()),
        protected_server_groups: Some(guard.protected_server_groups.clone()),
        test_mode: Some(guard.test_mode),
        connect_count,
        note: None,
    }
}

/// Fila del perfil ACTIVO sin conexión (`profile_list` 0.3.0): activo con
/// `connected: false` y los datos ESTÁTICOS del récord (dirección, modo de
/// handshake y protegidos G2 del perfil). Sin estado vivo ni `test_mode`
/// (desconocidos sin conectar — "null" en el JSON).
fn disconnected_current_entry(
    name: String,
    record: Option<&crate::profiles::Profile>,
) -> ProfileEntry {
    ProfileEntry {
        name,
        active: true,
        address: record.map(|p| format!("{}:{}", p.host, p.port)),
        client_mode: record.map(|p| format!("{:?}", p.client_mode)),
        connected: false,
        state: None,
        test_mode: None,
        protected_server_groups_count: record.map(|p| p.protected_server_groups.len()),
    }
}

// ---------------------------------------------------------------------------
// Tools (wrappers finos sobre los cores)
// ---------------------------------------------------------------------------

/// Estado de la conexión EDITOR compartida y del perfil activo.
///
/// English: status of the shared EDITOR connection — profile, connection
/// state, handshake mode, server version, editor cldbid+groups, protected
/// G2 groups, test_mode (G5) and how many real connections were made since
/// startup (1 = shared by all sessions, D8).
/// Español: estado de la conexión EDITOR compartida — perfil, estado, modo
/// de handshake, versión del servidor, cldbid+grupos del editor, grupos
/// protegidos G2, test_mode (G5) y cuántas conexiones reales se hicieron
/// desde el arranque (1 = compartida por todas las sesiones, D8).
#[tool_router(router = read_tools, vis = "pub(crate)", allow_empty)]
impl BotServer {
    /// Estado de la conexión EDITOR compartida y del perfil activo
    /// (read-only). English: shared EDITOR connection status. Español:
    /// estado de la conexión EDITOR compartida.
    ///
    /// 0.3.0: SIN conexión NO fuerza la conexión perezosa (D8): responde
    /// `connected: false` con la nota que guía hacia `server_connect` (y
    /// NINGÚN campo vivo). La conexión la arma la primera tool que la
    /// necesite.
    #[tool(name = "connection_status", annotations(read_only_hint = true))]
    async fn connection_status(
        &self,
    ) -> Result<Json<ConnectionStatusOutput>, crate::tools::ToolError> {
        let ctx: ToolCtx = self.tool_ctx();
        // Peek SIN conectar (D8): sólo la conexión viva del perfil actual.
        match ctx.profiles.current_if_connected() {
            Some(state) => Ok(Json(connection_status_connected(
                &state,
                ctx.session_id(),
                ctx.profiles.connect_count(),
            ))),
            None => Ok(Json(connection_status_disconnected(
                ctx.profiles.current(),
                ctx.session_id(),
                ctx.profiles.connect_count(),
            ))),
        }
    }

    /// EN: List managed profiles and which one this session serves
    /// (read-only). ES: lista los perfiles gestionados y cuál sirve esta
    /// sesión (sólo lectura).
    ///
    /// 0.3.0: la entrada del perfil ACTIVO NO conecta (D8): se enriquece con
    /// el estado sólo si YA está conectado; si no, sale como
    /// "current (disconnected)" con sus datos estáticos.
    #[tool(name = "profile_list", annotations(read_only_hint = true))]
    async fn profile_list(&self) -> Result<Json<ProfileListOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let known = ctx.profiles.known_profiles();
        let mut entries = Vec::new();
        for name in ctx.profiles.profile_names() {
            if name == ctx.profile() {
                // SIN conectar (D8): la fila viva sólo si YA está conectado.
                let record = known
                    .iter()
                    .find(|(nombre, _)| nombre == &name)
                    .map(|(_, perfil)| perfil);
                match ctx.profiles.current_if_connected() {
                    Some(state) => entries.push(active_profile_entry(&name, &state)),
                    None => entries.push(disconnected_current_entry(name, record)),
                }
            } else {
                entries.push(ProfileEntry::inactive(name));
            }
        }
        Ok(Json(profile_list_core(entries)))
    }

    /// EN: Server identity: version, platform, name, welcome message,
    /// online counts and readable `virtualserver_*` properties (read-only).
    /// ES: identidad del servidor: versión, plataforma, nombre, mensaje de
    /// bienvenida, contadores en línea y propiedades `virtualserver_*`
    /// legibles (sólo lectura).
    #[tool(name = "server_info", annotations(read_only_hint = true))]
    async fn server_info(&self) -> Result<Json<ServerInfoOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(server_info_core(state.api()).await?))
    }

    /// EN: Full channel tree as flat rows sorted by path (cid, parent,
    /// flags, talk power; read-only). ES: árbol completo de canales como
    /// filas planas ordenadas por ruta (cid, padre, flags, talk power;
    /// sólo lectura).
    #[tool(name = "channel_list", annotations(read_only_hint = true))]
    async fn channel_list(&self) -> Result<Json<ChannelListOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(channel_list_core(state.api()).await?))
    }

    /// EN: One channel in detail: properties + its assigned permissions
    /// (level 3; read-only). ES: un canal en detalle: propiedades + sus
    /// permisos asignados (nivel 3; sólo lectura).
    #[tool(name = "channel_get", annotations(read_only_hint = true))]
    async fn channel_get(
        &self,
        Parameters(args): Parameters<ChannelGetArgs>,
    ) -> Result<Json<ChannelDetailOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let cid = resolve_channel_arg(state.api(), &args.channel).await?;
        Ok(Json(channel_get_core(state.api(), cid).await?))
    }

    /// EN: List server or channel groups (read-only). DEFAULT: WITHOUT
    /// member/permission counts — one list read, fast (member_count and
    /// perm_count come back omitted). Pass counts=true to include the
    /// counts (2 extra commands per normal group; slow on big servers) —
    /// only when you actually need the sizes.
    /// ES: lista los grupos de servidor o de canal (sólo lectura). POR
    /// DEFECTO: SIN conteos de miembros/permisos — una sola lectura de
    /// lista, rápido (member_count y perm_count vienen omitidos). Pide
    /// counts=true para incluir los conteos (2 comandos extra por grupo
    /// normal; lento en servidores grandes) — sólo si de verdad necesitas
    /// los tamaños.
    /// Ejemplo / Example: {"kind":"server"}
    #[tool(name = "group_list", annotations(read_only_hint = true))]
    async fn group_list(
        &self,
        Parameters(args): Parameters<GroupListArgs>,
    ) -> Result<Json<GroupListOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        Ok(Json(
            group_list_core(state.api(), args.kind, args.counts.unwrap_or(false)).await?,
        ))
    }

    /// EN: Members of a server or channel group (read-only). ES: miembros
    /// de un grupo de servidor o de canal (sólo lectura).
    #[tool(name = "group_members", annotations(read_only_hint = true))]
    async fn group_members(
        &self,
        Parameters(args): Parameters<GroupMembersArgs>,
    ) -> Result<Json<GroupMembersOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let group_id =
            resolve_group_arg(state.api(), GroupKind::from(args.kind), &args.group).await?;
        Ok(Json(
            group_members_core(state.api(), args.kind, group_id).await?,
        ))
    }

    /// EN: Find a client by cldbid, uid or exact nickname; merges live data
    /// if connected (read-only). ES: busca un cliente por cldbid, uid o
    /// nickname exacto; fusiona datos vivos si está conectado (sólo
    /// lectura).
    #[tool(name = "client_find", annotations(read_only_hint = true))]
    async fn client_find(
        &self,
        Parameters(args): Parameters<ClientFindArgs>,
    ) -> Result<Json<ClientFindOutput>, ToolError> {
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let lookup = ClientLookup::parse(&args.query).map_err(resolve_tool_error)?;
        let resolved = resolve_client(state.api(), &lookup)
            .await
            .map_err(resolve_tool_error)?;
        Ok(Json(
            client_find_core(state.api(), resolved, args.connected_only).await?,
        ))
    }

    /// EN: Assigned permissions of any target (the 5 levels) enriched with
    /// catalog descriptions (read-only). ES: permisos asignados de
    /// cualquier destino (los 5 niveles) enriquecidos con descripciones del
    /// catálogo (sólo lectura).
    /// Ejemplo / Example: {"target_type":"client","client":"Bob"}
    #[tool(name = "perm_list", annotations(read_only_hint = true))]
    async fn perm_list(
        &self,
        Parameters(args): Parameters<PermListArgs>,
    ) -> Result<Json<PermListOutput>, ToolError> {
        // El destino se valida PRE-conexión (error visible sin tocar la red).
        let target_arg = args.resolved_target()?;
        let ctx = self.tool_ctx();
        let state = ctx.connected().await?;
        let target = resolve_perm_target(state.api(), &target_arg).await?;
        Ok(Json(
            perm_list_core(state.api(), state.catalog(), target).await?,
        ))
    }
}

// ---------------------------------------------------------------------------
// Tests offline: cores + capa de resolución con FakeServer (sin conexión)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use bed_core::catalog::Catalog;
    use bed_core::fake::FakeServer;
    use bed_core::guards::{GuardConfig, GuardedApi};
    use bed_core::model::{ChannelProps, Group, PermEntry, PermValue};
    use bed_core::resolve::resolve_group as resolve_group_core;
    use serde_json::json;

    use super::*;
    use crate::server::ProfileManager;
    use crate::tools::changes::counting::CountingApi;
    use crate::tools::schema::test_support;

    /// GuardConfig de espejo (igual que changes.rs/batch.rs): protegido [9],
    /// EDITOR cldbid 1 con grupos [9], SIN modo test. Para la api contable.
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

    /// Canal rápido para sembrar (props por defecto).
    fn ch(cid: u32, parent: Option<u32>, name: &str) -> Channel {
        Channel {
            cid,
            parent,
            order: None,
            name: name.to_owned(),
            props: ChannelProps::default(),
        }
    }

    /// Permiso rápido (sin negado/skip).
    fn pe(name: &str, value: PermValue) -> PermEntry {
        PermEntry {
            name: name.to_owned(),
            id: None,
            value,
            negated: false,
            skip: false,
        }
    }

    /// Estado no trivial sobre la siembra del fake (canal 1 por defecto,
    /// grupos 1–11, EDITOR cldbid=1 en sgid 9):
    ///
    /// ```text
    /// raíz: 1 "Default Channel" (default)
    ///   10 "Lobby" ── 20 "Games" ── 30 "Deep"   (profundidad 3)
    ///              └─ 40 "Zona Ñ"
    /// clientes: 1 EDITOR (conectado, sgid 9) · 7 "Solo En Base" (sólo BD,
    /// sgid 10) · 8 "Conectado Canal" (conectado, cgid 12 en cid 10)
    ///           · 9 "VIP Conectado" (conectado, sgid 50)
    /// grupos extra: 50 "[mcp-test] VIP" (server, normal)
    /// permisos: cid 20 con join_power=30 y un nombre NO catalogado
    /// (negado+skip)
    /// ```
    fn seeded() -> FakeServer {
        let api = FakeServer::new();
        api.add_channel(ch(10, None, "Lobby"))
            .add_channel(ch(20, Some(10), "Games"))
            .add_channel(ch(30, Some(20), "Deep"))
            .add_channel(ch(40, Some(10), "Zona Ñ"));
        api.add_client(ClientRef {
            cldbid: 7,
            clid: None,
            nickname: "Solo En Base".to_owned(),
            uid: Some("dbonly_uid_00000000000==".to_owned()),
            server_groups: vec![10],
            channel_group: None,
            channel: None,
        });
        api.add_client(ClientRef {
            cldbid: 8,
            clid: Some(8),
            nickname: "Conectado Canal".to_owned(),
            uid: None,
            server_groups: vec![],
            channel_group: Some(12),
            channel: Some(10),
        });
        api.add_client(ClientRef {
            cldbid: 9,
            clid: Some(9),
            nickname: "VIP Conectado".to_owned(),
            uid: Some("vipuid000000000000000==".to_owned()),
            server_groups: vec![50],
            channel_group: None,
            channel: Some(1),
        });
        api.add_group(Group {
            kind: GroupKind::Server,
            id: 50,
            name: "[mcp-test] VIP".to_owned(),
            type_: Some(1),
        });
        api.set_perms(
            PermTarget::Channel { cid: 20 },
            vec![
                pe("i_channel_needed_join_power", PermValue::Int(30)),
                PermEntry {
                    name: "i_permiso_inexistente_en_catalogo".to_owned(),
                    id: None,
                    value: PermValue::Int(5),
                    negated: true,
                    skip: true,
                },
            ],
        );
        api
    }

    // ---- channel_list ----

    #[tokio::test]
    async fn channel_list_sorted_by_path_with_depth() {
        let api = seeded();
        let out = channel_list_core(&api).await.unwrap();
        assert_eq!(out.count, out.channels.len());
        assert!(out.count >= 5, "default + 4 sembrados: {}", out.summary);
        let paths: Vec<&str> = out.channels.iter().map(|c| c.path.as_str()).collect();
        let mut sorted = paths.clone();
        sorted.sort_unstable();
        assert_eq!(paths, sorted, "ordenado por path: {paths:?}");
        let default = out
            .channels
            .iter()
            .find(|c| c.default_channel)
            .expect("default");
        assert_eq!(default.path, "Default Channel");
        assert_eq!(default.depth, 1);
        let deep = out
            .channels
            .iter()
            .find(|c| c.path == "Lobby/Games/Deep")
            .expect("deep");
        assert_eq!(deep.cid, 30);
        assert_eq!(deep.parent, Some(20));
        assert_eq!(deep.depth, 3);
        // Nombres CRUDOS a la salida (sin normalizar ni tocar).
        assert!(out.channels.iter().any(|c| c.name == "Zona Ñ"));
        println!("default channel line (offline): {default:?}");
    }

    // ---- channel_get ----

    #[tokio::test]
    async fn channel_get_by_cid_returns_props_and_perms() {
        let api = seeded();
        let out = channel_get_core(&api, 20).await.unwrap();
        assert_eq!(out.channel.cid, 20);
        assert_eq!(out.channel.path, "Lobby/Games");
        assert_eq!(out.channel.name, "Games");
        assert_eq!(out.channel.depth, 2);
        assert_eq!(out.perms.len(), 2, "{}", out.summary);
        let join = out
            .perms
            .iter()
            .find(|p| p.name == "i_channel_needed_join_power")
            .expect("join power");
        assert_eq!(join.value, 30);
        assert!(!join.negated && !join.skip);
        let rara = out
            .perms
            .iter()
            .find(|p| p.name == "i_permiso_inexistente_en_catalogo")
            .expect("permiso sembrado");
        assert!(rara.negated && rara.skip);
        assert!(out.summary.contains("Lobby/Games"), "{}", out.summary);
    }

    #[tokio::test]
    async fn channel_get_unknown_cid_is_visible_bilingual_error() {
        let api = seeded();
        let err = channel_get_core(&api, 999).await.unwrap_err();
        let msg = err.message();
        assert!(msg.contains("cid=999"), "mensaje: {msg}");
        assert!(msg.contains("Spanish"), "bilingüe: {msg}");
    }

    // ---- resolución de argumentos (errores con hermanos visibles) ----

    #[tokio::test]
    async fn resolve_channel_arg_unknown_path_lists_siblings() {
        let api = seeded();
        let err = resolve_channel_arg(&api, "Lobby/Nope").await.unwrap_err();
        let msg = err.message();
        assert!(msg.contains("not found"), "mensaje: {msg}");
        assert!(msg.contains("'Games'(cid=20)"), "hermanos: {msg}");
        assert!(msg.contains("Spanish"), "bilingüe: {msg}");
    }

    #[tokio::test]
    async fn resolve_channel_arg_happy_id_and_path() {
        let api = seeded();
        assert_eq!(
            resolve_channel_arg(&api, "Lobby/Games/Deep").await.unwrap(),
            30
        );
        assert_eq!(resolve_channel_arg(&api, " 20 ").await.unwrap(), 20);
        // El canal por defecto del fake (cid 1) también es alcanzable.
        assert_eq!(resolve_channel_arg(&api, "1").await.unwrap(), 1);
    }

    #[tokio::test]
    async fn resolve_group_arg_not_found_lists_existing_groups() {
        let api = seeded();
        let err = resolve_group_arg(&api, GroupKind::Server, "No Existe")
            .await
            .unwrap_err();
        let msg = err.message();
        assert!(
            msg.contains("Server Admin"),
            "hint con grupos reales: {msg}"
        );
        assert!(msg.contains("Spanish"), "bilingüe: {msg}");
    }

    // ---- group_list ----

    #[tokio::test]
    async fn group_list_server_counts_only_assignable_groups() {
        let api = seeded();
        let out = group_list_core(&api, GroupKindArg::Server, true)
            .await
            .unwrap();
        assert_eq!(out.kind, GroupKindArg::Server);
        let sa = out
            .groups
            .iter()
            .find(|g| g.id == 9)
            .expect("Server Admin normal");
        assert_eq!(sa.name, "Server Admin");
        assert_eq!(sa.type_, Some(1));
        assert_eq!(sa.type_name, Some("normal"));
        assert_eq!(sa.member_count, Some(1), "el EDITOR cldbid=1");
        assert!(sa.perm_count.unwrap() >= 20, "SERVER_ADMIN_PERMS del fake");
        let template = out.groups.iter().find(|g| g.id == 3).expect("plantilla");
        assert_eq!(template.type_name, Some("template"));
        assert_eq!(template.member_count, None, "plantilla sin conteo");
        assert_eq!(template.perm_count, None);
        let query = out.groups.iter().find(|g| g.id == 2).expect("query");
        assert_eq!(query.type_name, Some("query"));
        assert_eq!(query.member_count, None);
    }

    #[tokio::test]
    async fn group_list_channel_counts_assignments() {
        let api = seeded();
        let out = group_list_core(&api, GroupKindArg::Channel, true)
            .await
            .unwrap();
        let admin = out
            .groups
            .iter()
            .find(|g| g.id == 12)
            .expect("Channel Admin");
        assert_eq!(admin.type_name, Some("normal"));
        assert_eq!(
            admin.member_count,
            Some(1),
            "cliente 8 con cgid 12 en cid 10"
        );
        let template = out.groups.iter().find(|g| g.id == 6).expect("plantilla");
        assert_eq!(template.member_count, None);
    }

    // ---- group_list sin conteos (default, ola 2) ----

    /// Default (counts absent/false): UN comando de lista, SIN conteos —
    /// member_count/perm_count vienen `None` para TODOS los grupos
    /// (plantilla/query y normales por igual). Usa la api contable
    /// compartida (`crate::tools::changes::counting::CountingApi`): cada
    /// lectura de la api cuenta como su comando del cable.
    #[tokio::test]
    async fn group_list_default_sin_counts_es_un_solo_comando() {
        let contador = CountingApi::new(GuardedApi::new(seeded(), guard_config()));
        let out = group_list_core(&contador, GroupKindArg::Server, false)
            .await
            .unwrap();
        assert_eq!(contador.total(), 1, "UNA lectura: {:?}", contador.nombres());
        assert_eq!(contador.n("servergrouplist"), 1);
        assert_eq!(
            contador.n("permlist"),
            0,
            "sin conteos: 0 lecturas de permisos"
        );
        assert_eq!(
            contador.n("servergroupclientlist"),
            0,
            "sin conteos: 0 lecturas de miembros"
        );
        assert!(
            out.groups
                .iter()
                .all(|g| g.member_count.is_none() && g.perm_count.is_none()),
            "ningún conteo: {:?}",
            out.groups
        );
        assert_eq!(out.count, out.groups.len());

        // kind=channel: igual (y SIN lectura de asignaciones).
        let contador = CountingApi::new(GuardedApi::new(seeded(), guard_config()));
        let out = group_list_core(&contador, GroupKindArg::Channel, false)
            .await
            .unwrap();
        assert_eq!(contador.total(), 1, "sólo channelgrouplist");
        assert_eq!(contador.n("channelgroupclientlist"), 0, "sin asignaciones");
        assert!(
            out.groups
                .iter()
                .all(|g| g.member_count.is_none() && g.perm_count.is_none())
        );
    }

    /// counts=true: el comportamiento previo — 1 lista + 2 comandos por
    /// grupo ASIGNABLE (miembros + permisos); plantilla/query siguen sin
    /// conteo. El fixture siembra 4 normales (9/10/11 + [mcp-test] VIP=50)
    /// → 1 + 2×4.
    #[tokio::test]
    async fn group_list_con_counts_cuesta_1_mas_2_por_grupo_asignable() {
        let contador = CountingApi::new(GuardedApi::new(seeded(), guard_config()));
        let out = group_list_core(&contador, GroupKindArg::Server, true)
            .await
            .unwrap();
        assert_eq!(contador.n("servergrouplist"), 1, "una lista");
        // Grupos ASIGNABLES (type 1) del fixture: 9, 10, 11 y 50.
        let asignables = out.groups.iter().filter(|g| g.type_ == Some(1)).count();
        assert_eq!(asignables, 4);
        assert_eq!(
            contador.n("servergroupclientlist"),
            asignables,
            "miembros por asignable"
        );
        assert_eq!(contador.n("permlist"), asignables, "permisos por asignable");
        assert_eq!(
            contador.total(),
            1 + 2 * asignables,
            "1 + 2×N comandos: {:?}",
            contador.nombres()
        );
    }

    // ---- group_members ----

    #[tokio::test]
    async fn group_members_server_by_id_and_unique_name() {
        let api = seeded();
        let out = group_members_core(&api, GroupKindArg::Server, 9)
            .await
            .unwrap();
        assert_eq!(out.kind, GroupKindArg::Server);
        assert_eq!(out.group_name, "Server Admin");
        assert_eq!(out.members.len(), 1);
        assert_eq!(out.members[0].cldbid, 1, "el EDITOR");
        assert!(
            out.members[0]
                .nickname
                .as_deref()
                .is_some_and(|n| n.contains("EDITOR"))
        );

        // Por nombre: sólo si es ÚNICO dentro del kind ("Server Admin" está
        // duplicado plantilla+normal en la siembra; "[mcp-test] VIP" no).
        let gid = resolve_group_core(
            &api,
            GroupKind::Server,
            &GroupRef::Name("[mcp-test] VIP".into()),
        )
        .await
        .unwrap();
        assert_eq!(gid, 50);
        let out = group_members_core(&api, GroupKindArg::Server, gid)
            .await
            .unwrap();
        assert_eq!(out.members.len(), 1);
        assert_eq!(out.members[0].cldbid, 9);
        assert_eq!(
            out.members[0].channel, None,
            "server groups no llevan canal"
        );
    }

    #[tokio::test]
    async fn group_members_channel_enriches_via_db_info() {
        let api = seeded();
        let out = group_members_core(&api, GroupKindArg::Channel, 12)
            .await
            .unwrap();
        assert_eq!(out.members.len(), 1, "{}", out.summary);
        let member = &out.members[0];
        assert_eq!(member.cldbid, 8);
        assert_eq!(member.channel, Some(10), "el canal donde ejerce el grupo");
        assert_eq!(member.nickname.as_deref(), Some("Conectado Canal"));
    }

    #[tokio::test]
    async fn group_members_unknown_group_is_visible_error() {
        let api = seeded();
        let err = group_members_core(&api, GroupKindArg::Server, 999)
            .await
            .unwrap_err();
        let msg = err.message();
        assert!(msg.contains("999"), "mensaje: {msg}");
        assert!(msg.contains("Spanish"), "bilingüe: {msg}");
    }

    // ---- client_find ----

    #[tokio::test]
    async fn client_find_merges_connected_data() {
        let api = seeded();
        let lookup = ClientLookup::parse("Bot Edicion (EDITOR)").unwrap();
        let resolved = bed_core::resolve::resolve_client(&api, &lookup)
            .await
            .unwrap();
        let out = client_find_core(&api, resolved, false).await.unwrap();
        assert_eq!(out.cldbid, 1);
        assert!(out.connected);
        assert_eq!(out.clid, Some(1));
        assert!(out.groups.contains(&9), "grupos: {:?}", out.groups);
        assert!(out.summary.contains("CONNECTED"), "{}", out.summary);
    }

    #[tokio::test]
    async fn client_find_db_only_and_connected_only_guard() {
        let api = seeded();
        let lookup = ClientLookup::parse("Solo En Base").unwrap();
        let resolved = bed_core::resolve::resolve_client(&api, &lookup)
            .await
            .unwrap();
        let out = client_find_core(&api, resolved.clone(), false)
            .await
            .unwrap();
        assert!(!out.connected);
        assert_eq!(out.clid, None);
        assert!(
            out.groups.contains(&10),
            "grupos de la fila de BD: {:?}",
            out.groups
        );

        let err = client_find_core(&api, resolved, true).await.unwrap_err();
        let msg = err.message();
        assert!(msg.contains("NOT connected"), "mensaje: {msg}");
        assert!(msg.contains("connected_only=false"), "solución: {msg}");
    }

    #[tokio::test]
    async fn client_find_by_cldbid() {
        let api = seeded();
        let lookup = ClientLookup::parse("7").unwrap();
        let resolved = bed_core::resolve::resolve_client(&api, &lookup)
            .await
            .unwrap();
        assert_eq!(resolved.cldbid, 7);
        let out = client_find_core(&api, resolved, false).await.unwrap();
        assert_eq!(out.nickname, "Solo En Base");
    }

    // ---- perm_list ----

    #[tokio::test]
    async fn perm_list_enriches_with_catalog_and_flags_uncatalogued() {
        let api = seeded();
        let live = api.permission_list().await.unwrap();
        let catalog = CatalogView::merge(Catalog::embedded(), &live);

        let out = perm_list_core(&api, &catalog, PermTarget::ServerGroup { sgid: 9 })
            .await
            .unwrap();
        assert_eq!(out.target_kind, "server_group");
        assert_eq!(out.target_id, "sgid=9");
        let perm = out
            .perms
            .iter()
            .find(|p| p.name == "i_permission_modify_power")
            .expect("permiso del Server Admin");
        assert_eq!(perm.kind, "int");
        assert_eq!(perm.value, 75);
        assert!(!perm.uncatalogued);
        println!("perm_list entry (offline): {perm:?}");

        let out = perm_list_core(&api, &catalog, PermTarget::Channel { cid: 20 })
            .await
            .unwrap();
        assert_eq!(out.target_kind, "channel");
        let rara = out
            .perms
            .iter()
            .find(|p| p.name == "i_permiso_inexistente_en_catalogo")
            .expect("no catalogado");
        assert!(rara.uncatalogued, "no está en el catálogo: {rara:?}");
        assert!(rara.desc_en.is_none());
        assert_eq!(rara.kind, "int", "prefijo i_ → int");
        assert!(rara.negated && rara.skip);
        let join = out
            .perms
            .iter()
            .find(|p| p.name == "i_channel_needed_join_power")
            .expect("join power catalogado");
        assert_eq!(join.kind, "int");
        assert!(!join.uncatalogued);
    }

    /// Anti-drift `perm_list` (0.2.1): el esquema publicado y
    /// [`PermListArgs`] describen exactamente lo mismo. Mismo mecanismo
    /// round-trip que en changes.rs (ver el bloque de comentarios allí):
    /// el `JsonSchema` del Args delega en `PermListArgsSchema`, así que el
    /// contraste es contra el esquema PUBLICADO del router, con los
    /// helpers compartidos de `crate::tools::schema::test_support`.
    #[test]
    fn drift_perm_list_esquema_publicado_vs_args() {
        const TOOL: &str = "perm_list";
        let schema = test_support::esquema_publicado(TOOL);
        let requeridos = test_support::requeridos(&schema);
        let completo = test_support::poblado_de(&schema);

        // 1) El JSON poblado deserializa con el Args real y TODOS los
        //    campos planos llegan en `Some` (el legado, que no se publica,
        //    queda vacío). perm_list no tiene campo requerido.
        assert!(requeridos.is_empty(), "todo opcional: {requeridos:?}");
        let args: PermListArgs = serde_json::from_value(completo.clone())
            .expect("el esquema publicado deserializa con PermListArgs");
        assert!(args.target_type.is_some(), "target_type: {args:?}");
        assert!(args.group.is_some(), "group: {args:?}");
        assert!(args.channel.is_some(), "channel: {args:?}");
        assert!(args.client.is_some(), "client: {args:?}");
        assert!(args.target.is_none(), "el legado no se publica: {args:?}");

        // 2) REQUIRED-ness espejo→serde (nada requerido: quitar cualquier
        //    propiedad publicada NO puede rechazar).
        test_support::drift_requiredness::<PermListArgs>(
            TOOL,
            &completo,
            &test_support::propiedades(&schema),
            &requeridos,
        );

        // 3) Campos del Args que el esquema no publica → fallo con nombre.
        let poblado = serde_json::to_value(PermListArgs {
            target_type: Some(TargetType::Client),
            group: Some("x".to_owned()),
            channel: Some("x".to_owned()),
            client: Some("x".to_owned()),
            target: Some(json!({})),
        })
        .expect("PermListArgs serializa");
        test_support::drift_campos_publicados(TOOL, &poblado, &["target"]);
    }

    // ---- server_info / profile_list ----

    #[tokio::test]
    async fn server_info_reads_counts_and_props() {
        let api = seeded();
        let out = server_info_core(&api).await.unwrap();
        assert_eq!(out.version, "1.5.6");
        assert_eq!(out.platform, "Linux");
        assert_eq!(out.name, "TeaSpeak Test Server");
        assert!(!out.welcome.is_empty());
        assert_eq!(out.channels_online, Some(1));
        assert_eq!(out.clients_online, Some(1));
        assert!(out.properties.contains_key("virtualserver_name"));
        assert!(!out.summary.is_empty());
    }

    #[test]
    fn profile_list_summary_and_count() {
        let out = profile_list_core(vec![
            ProfileEntry {
                name: "local".to_owned(),
                active: true,
                address: Some("teaspeak:9987".to_owned()),
                client_mode: Some("Teaspeak".to_owned()),
                connected: true,
                state: Some("Connected".to_owned()),
                test_mode: Some(false),
                protected_server_groups_count: Some(1),
            },
            ProfileEntry::inactive("principal".to_owned()),
        ]);
        assert_eq!(out.count, 2);
        assert!(out.summary.contains("local"), "{}", out.summary);
        assert!(out.profiles[0].active);
        let other = &out.profiles[1];
        assert!(!other.active);
        assert!(!other.connected);
        assert!(other.address.is_none() && other.test_mode.is_none());
    }

    // ---- connection_status / profile_list SIN conexión (0.3.0, ola 2) ----
    //
    // Las dos tools ya NO fuerzan la conexión perezosa (D8): el peek es
    // `ProfileManager::current_if_connected` (sólo la conexión YA viva) y
    // sin conexión responden con la guía hacia `server_connect`. Los tests
    // usan un `BotServer` real sobre un temp-dir SIN conectar (current=None
    // o perfil seleccionado sin celda): jamás toca la red.

    /// Directorio temporal único, borrado al soltarlo (mismo patrón que
    /// `data.rs`).
    struct TempDir(PathBuf);

    impl TempDir {
        fn nuevo(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("el reloj del sistema avanza")
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "bot-edicion-tools-read-{tag}-{}-{nanos}",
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

    /// Core SIN conexión: `connected:false`, estado "Disconnected", sin
    /// campos vivos y con la nota que guía hacia `server_connect`.
    #[test]
    fn connection_status_sin_conexion_guia_hacia_server_connect() {
        let out = connection_status_disconnected(Some("local".to_owned()), "ses-1", 0);
        assert!(!out.connected);
        assert_eq!(out.profile.as_deref(), Some("local"));
        assert_eq!(out.state, "Disconnected");
        assert!(out.mode_used.is_none() && out.editor_cldbid.is_none());
        assert!(out.protected_server_groups.is_none() && out.test_mode.is_none());
        let note = out.note.as_deref().expect("nota");
        assert!(note.contains("server_connect"), "{note}");
        assert!(note.contains("reconnects"), "{note}");
        assert!(note.contains("reconecta"), "bilingüe: {note}");

        // Sin perfil actual: `profile` es null.
        let out = connection_status_disconnected(None, "ses-1", 0);
        assert!(out.profile.is_none());
    }

    /// La tool `connection_status` SIN perfil actual responde
    /// `connected:false` + nota, SIN conectar (BotServer real, temp-dir).
    #[tokio::test]
    async fn connection_status_tool_sin_conexion_responde_connected_false() {
        let tmp = TempDir::nuevo("status-sin-conexion");
        let manager = Arc::new(ProfileManager::open(tmp.ruta()).expect("abrir perfiles"));
        let server = BotServer::new(String::new(), Arc::clone(&manager)); // current = None

        let out = server.connection_status().await.expect("sin conexión");
        assert!(!out.0.connected);
        assert_eq!(out.0.profile, None);
        assert_eq!(out.0.state, "Disconnected");
        assert!(
            out.0
                .note
                .as_deref()
                .is_some_and(|n| n.contains("server_connect")),
            "nota: {:?}",
            out.0.note
        );
        // El peek jamás conectó: ningún intento real.
        assert_eq!(manager.connect_count(), 0);
    }

    /// La tool `profile_list` SIN conexión marca la entry del current como
    /// activa-desconectada con sus datos estáticos (sin conectar nada).
    #[tokio::test]
    async fn profile_list_tool_sin_conexion_enrichce_con_estaticos() {
        let tmp = TempDir::nuevo("lista-sin-conexion");
        std::fs::write(
            tmp.ruta().join("profiles.toml"),
            "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\nclient_mode = \"teaspeak\"\
             \nprotected_server_groups = [6]\n\n\
             [profiles.otro]\nhost = \"elsewhere\"\nport = 4100\n",
        )
        .expect("escribir profiles.toml");
        let manager = Arc::new(ProfileManager::open(tmp.ruta()).expect("abrir perfiles"));
        let server = BotServer::new("local".to_owned(), Arc::clone(&manager));

        let out = server.profile_list().await.expect("sin conexión");
        assert_eq!(out.0.count, 2);
        let local = out
            .0
            .profiles
            .iter()
            .find(|p| p.name == "local")
            .expect("local");
        assert!(local.active);
        assert!(!local.connected, "sin conexión: connected=false");
        assert_eq!(local.address.as_deref(), Some("teaspeak:9987"));
        assert_eq!(local.client_mode.as_deref(), Some("Teaspeak"));
        assert_eq!(local.protected_server_groups_count, Some(1));
        assert!(
            local.state.is_none() && local.test_mode.is_none(),
            "sin vivo"
        );
        let otro = out
            .0
            .profiles
            .iter()
            .find(|p| p.name == "otro")
            .expect("otro");
        assert!(!otro.active && !otro.connected);

        // El listado jamás conectó (D8 intacto).
        assert_eq!(manager.connect_count(), 0);
    }

    /// Con conexión REAL la fila activa de `profile_list` sigue viva (el
    /// caso conectado es live; aquí sólo el core conectado).
    #[test]
    fn disconnected_current_entry_con_record_estatico() {
        let record = crate::profiles::Profile {
            host: "teaspeak".to_owned(),
            port: 9987,
            client_mode: crate::profiles::ClientMode::Teaspeak,
            nickname_prefix: "Bot Edicion".to_owned(),
            rate_limit_cmds_per_sec: 4,
            probe_concurrency: 3,
            protected_server_groups: vec![6],
        };
        let entry = disconnected_current_entry("local".to_owned(), Some(&record));
        assert!(entry.active && !entry.connected);
        assert_eq!(entry.address.as_deref(), Some("teaspeak:9987"));
        assert_eq!(entry.client_mode.as_deref(), Some("Teaspeak"));
        assert_eq!(entry.protected_server_groups_count, Some(1));
        assert!(entry.state.is_none() && entry.test_mode.is_none());

        // Sin récord (raro: el current no está en el mapa) sigue activa.
        let entry = disconnected_current_entry("fantasma".to_owned(), None);
        assert!(entry.active && !entry.connected);
        assert!(entry.address.is_none());
    }
}
